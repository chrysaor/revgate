use revgate::domain::{MaxP95IncreasePct, RevisionTally, Route, RunId};
use revgate::verdict::{Kind, judge};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    num::NonZeroU64,
    process::ExitCode,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    v: u8,
    run: String,
    baseline: String,
    candidate: String,
    route: String,
    source: String,
    profile: String,
    start: u64,
    end: u64,
    expected_baseline: u64,
    expected_candidate: u64,
    floor: NonZeroU64,
    max_delta_pp: String,
    #[serde(default, deserialize_with = "history")]
    history: Option<History>,
    checks: Vec<Check>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct History {
    run: String,
    max_age_s: NonZeroU64,
    load_tolerance_pct: u8,
}
fn history<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<History>, D::Error> {
    History::deserialize(d).map(Some)
}

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Limit {
    IncreasePct,
    Ms,
}
#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Required,
    Report,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Check {
    p: u8,
    limit: Limit,
    value: String,
    mode: Mode,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    v: u8,
    run: String,
    revision: String,
    route: String,
    profile: String,
    source: String,
    start: u64,
    end: u64,
    expected: u64,
    errors: u64,
    format: String,
    bins: Vec<(u64, u64)>,
}
impl Snapshot {
    fn validate(&self, expected: u64, now: u64) -> Option<RevisionTally> {
        if self.v != 1
            || self.expected != expected
            || expected == 0
            || self.end > now
            || self.start >= self.end
            || self.source.parse::<RunId>().is_err()
            || self.profile.parse::<RunId>().is_err()
            || !matches!(self.format.as_str(), "exact_us" | "buckets_us")
        {
            return None;
        }
        let mut last = None;
        let mut n = self.errors;
        for &(upper, count) in &self.bins {
            if last.is_some_and(|x| x >= upper) || upper == u64::MAX {
                return None;
            }
            n = n.checked_add(count)?;
            last = Some(upper);
        }
        if n != expected {
            return None;
        }
        Some(RevisionTally {
            revision: self.revision.parse().ok()?,
            observed: n,
            http_5xx: self.errors,
        })
    }
    fn bounds(&self, p: u8) -> Option<(u64, u64)> {
        let n = self.expected - self.errors;
        if n < if p == 95 { 72 } else { 368 } {
            return None;
        }
        let rank = (u128::from(n) * u128::from(p)).div_ceil(100);
        let mut lower = 0;
        let mut cumulative = 0;
        for &(upper, count) in &self.bins {
            cumulative += u128::from(count);
            if cumulative >= rank {
                return Some((
                    if self.format == "exact_us" {
                        upper
                    } else {
                        lower
                    },
                    upper,
                ));
            }
            lower = upper + 1;
        }
        None
    }
}
fn status(k: Kind) -> &'static str {
    match k {
        Kind::Pass => "pass",
        Kind::Regression => "regression",
        Kind::Inconclusive => "inconclusive",
    }
}
fn evaluate(plan: &str, base: &str, cand: &str, now: u64) -> Result<(u8, Value), u8> {
    let p: Plan = serde_json::from_str(plan).map_err(|_| 2u8)?;
    let b: Snapshot = serde_json::from_str(base).map_err(|_| 3u8)?;
    let c: Snapshot = serde_json::from_str(cand).map_err(|_| 3u8)?;
    if p.v != 1
        || p.run.parse::<RunId>().is_err()
        || p.route.parse::<Route>().is_err()
        || p.baseline == p.candidate
        || p.checks.is_empty()
        || p.checks.len() > 4
    {
        return Err(2);
    }
    let bt = b.validate(p.expected_baseline, now).ok_or(3u8)?;
    let ct = c.validate(p.expected_candidate, now).ok_or(3u8)?;
    if b.revision != p.baseline
        || c.revision != p.candidate
        || c.run != p.run
        || b.route != p.route
        || c.route != p.route
        || c.start != p.start
        || c.end != p.end
        || c.source != p.source
        || c.profile != p.profile
        || b.profile != c.profile
        || b.source != c.source
        || b.format != c.format
    {
        return Err(3);
    }
    if let Some(h) = &p.history {
        if h.run == p.run || h.run.parse::<RunId>().is_err() || h.load_tolerance_pct > 100 {
            return Err(2);
        }
        if b.run != h.run
            || b.end > c.start
            || now - b.end > h.max_age_s.get()
            || b.end - b.start != c.end - c.start
            || u128::from(b.expected.abs_diff(c.expected)) * 100
                > u128::from(b.expected) * u128::from(h.load_tolerance_pct)
        {
            return Err(3);
        }
    } else if b.run != c.run || b.start != c.start || b.end != c.end {
        return Err(3);
    }
    let rate = judge(&bt, &ct, p.floor, p.max_delta_pp.parse().map_err(|_| 2u8)?).kind();
    let mut overall = rate;
    let mut checks = Vec::new();
    let mut seen = BTreeSet::new();
    for check in &p.checks {
        if !matches!(check.p, 95 | 99) || !seen.insert((check.p, check.limit)) {
            return Err(2);
        }
        let value = check.value.parse::<MaxP95IncreasePct>().map_err(|_| 2u8)?;
        let scale = 10u128.pow(value.fraction_digits());
        let m = u128::from(value.mantissa());
        let fits = |x: u64, y: u64| match check.limit {
            Limit::Ms => u128::from(y) * scale <= m * 1000,
            Limit::IncreasePct => {
                u128::from(y.saturating_sub(x)) * 100 * scale <= u128::from(x) * m
            }
        };
        let baseline = b.bounds(check.p);
        let candidate = c.bounds(check.p);
        let mut increase = None;
        let (kind, reason) = match (baseline, candidate) {
            (Some((lo, hi)), Some((min, max)))
                if rate != Kind::Inconclusive
                    && b.expected - b.errors >= p.floor.get()
                    && c.expected - c.errors >= p.floor.get() =>
            {
                if lo == hi && min == max && lo != 0 {
                    increase = Some((min as f64 - lo as f64) * 100.0 / lo as f64);
                }
                if fits(lo, max) {
                    (Kind::Pass, "within_limit")
                } else if !fits(hi, min) {
                    (Kind::Regression, "above_limit")
                } else {
                    (Kind::Inconclusive, "ambiguous_bucket")
                }
            }
            _ => (Kind::Inconclusive, "insufficient_samples"),
        };
        if check.mode == Mode::Required {
            overall = overall.max(kind);
        }
        checks.push(json!({"check":check,"baseline_us":baseline,"candidate_us":candidate,"increase_pct":increase,"status":status(kind),"reason":reason}));
    }
    let code = match overall {
        Kind::Pass => 0,
        Kind::Regression => 1,
        Kind::Inconclusive => 3,
    };
    let summary = |s: &Snapshot| json!({"revision":s.revision,"run":s.run,"start":s.start,"end":s.end,"eligible":s.expected-s.errors,"errors":s.errors});
    Ok((
        code,
        json!({"v":1,"status":status(overall),"baseline":summary(&b),"candidate":summary(&c),"route":p.route,"source":b.source,"profile":b.profile,"historical":p.history.is_some(),"rate":status(rate),"checks":checks}),
    ))
}
fn decide(plan: &str, base: &str, cand: &str, now: u64) -> (u8, Value) {
    evaluate(plan,base,cand,now).unwrap_or_else(|code|(code,json!({"v":1,"status":"inconclusive","reason":if code==2{"invalid_policy"}else{"unusable_snapshot"}})))
}
fn file(key: &str) -> Option<String> {
    let f = std::fs::File::open(std::env::var_os(key)?).ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let mut buf = String::new();
    let n = f.take((16 << 20) + 1).read_to_string(&mut buf).ok()?;
    (n <= 16 << 20).then_some(buf)
}
fn main() -> ExitCode {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (code, body) = decide(
        &file("REVGATE_POLICY").unwrap_or_default(),
        &file("REVGATE_BASELINE_FILE").unwrap_or_default(),
        &file("REVGATE_CANDIDATE_FILE").unwrap_or_default(),
        now,
    );
    if writeln!(std::io::stdout().lock(), "{body}").is_err() {
        return ExitCode::from(5);
    }
    ExitCode::from(code)
}
#[cfg(test)]
mod tests {
    use super::*;
    const P: &str = include_str!("latency/policy.json");
    const B: &str = include_str!("latency/blue.json");
    const C: &str = include_str!("latency/green.json");
    #[test]
    fn compares_each_objective() {
        let (code, out) = decide(P, B, C, 200);
        assert_eq!(code, 1);
        assert_eq!(out["checks"][0]["status"], "pass");
        assert_eq!(out["checks"][1]["increase_pct"], 50.0);
        assert_eq!(out["checks"][2]["status"], "pass");
        assert_eq!(decide(P, B, &C.replace("450000", "360000"), 200).0, 0);
        assert_eq!(decide(P, B, &C.replace("450000", "360001"), 200).0, 1);
        assert_eq!(
            decide(
                &P.replace("\"20\"", "\"50\""),
                B,
                &C.replace("110000", "110001"),
                200
            )
            .0,
            1
        );
        assert_eq!(
            decide(
                &P.replace("\"20\",\"mode\":\"required\"", "\"20\",\"mode\":\"report\""),
                B,
                C,
                200
            )
            .0,
            0
        );
    }
    #[test]
    fn invalid_or_unmatched_inputs_hold() {
        for bad in [
            B.replace("live-8", "live-7"),
            B.replace("950", "949"),
            B.replace("blue", "green"),
            B.replace("steady", "burst"),
            B.replace("100000", "400000"),
            B.replace("100,", "99,"),
            B.replace("sender", "other"),
        ] {
            assert_eq!(decide(P, &bad, C, 200).0, 3, "{bad}");
        }
        assert_eq!(decide(P, B, C, 199).0, 3);
        assert_eq!(
            decide(&P.replace("\"floor\":1000", "\"floor\":1001"), B, C, 200).0,
            3
        );
    }
    #[test]
    fn refuses_ambiguous_histograms() {
        assert_eq!(
            decide(
                P,
                &B.replace("exact_us", "buckets_us"),
                &C.replace("exact_us", "buckets_us"),
                200
            )
            .0,
            3
        );
        assert_eq!(
            decide(P, &B.replace("100000", "0").replace("300000", "1"), C, 200).0,
            1
        );
    }
}
#[test]
fn historical_is_explicit_and_expires() {
    let prior = include_str!("latency/blue.json")
        .replace("live-8", "old")
        .replace("\"start\":100,\"end\":200", "\"start\":0,\"end\":100");
    let next = include_str!("latency/green.json").replace("450000", "350000");
    let plan = include_str!("latency/policy.json").replace(
        "\"v\":1",
        r#""v":1,"history":{"run":"old","max_age_s":100,"load_tolerance_pct":5}"#,
    );
    assert_eq!(decide(&plan, &prior, &next, 200).0, 0);
    assert_eq!(decide(&plan, &prior, &next, 201).0, 3);
    assert_eq!(
        decide(&plan, &prior.replace("steady", "burst"), &next, 200).0,
        3
    );
}

#[test]
fn protects_eligible_floor_and_pinned_profile() {
    let p = include_str!("latency/policy.json");
    let b = include_str!("latency/blue.json");
    let c = include_str!("latency/green.json").replace("450000", "350000");
    assert_eq!(
        decide(
            p,
            &b.replace("\"errors\":0", "\"errors\":1")
                .replace("950", "949"),
            &c,
            200
        )
        .0,
        3
    );
    assert_eq!(
        decide(
            p,
            &b.replace("steady", "burst"),
            &c.replace("steady", "burst"),
            200
        )
        .0,
        3
    );
}

#[test]
fn nearest_rank_needs_enough_eligible_observations() -> Result<(), serde_json::Error> {
    let mut s: Snapshot = serde_json::from_str(include_str!("latency/blue.json"))?;
    for (p, floor) in [(95, 72), (99, 368)] {
        s.expected = floor;
        s.bins = vec![(0, floor)];
        assert_eq!(s.bounds(p), Some((0, 0)));
        s.expected = floor - 1;
        s.bins = vec![(0, floor - 1)];
        assert_eq!(s.bounds(p), None);
    }
    Ok(())
}

#[test]
fn policy_is_strict_about_modes_duplicates_and_history() {
    let p = include_str!("latency/policy.json");
    let b = include_str!("latency/blue.json");
    let c = include_str!("latency/green.json");
    for bad in [
        p.replace("required", "ignore"),
        p.replace("95,", "99,"),
        p.replace("\"v\":1", r#""v":1,"history":null"#),
    ] {
        assert_eq!(decide(&bad, b, c, 200).0, 2);
    }
    let zero = decide(p, &b.replace("100000", "0"), c, 200);
    assert_eq!(zero.1["checks"][0]["increase_pct"], Value::Null);
    assert_eq!(zero.1["checks"][0]["status"], "regression");
}
