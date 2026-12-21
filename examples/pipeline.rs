use revgate::domain::{
    MaxDeltaPp, MaxP95IncreasePct, Observation, Revision, RevisionTally, Route, RunId,
};
use revgate::report::PercentileOutput;
use revgate::verdict::{Kind, Percentiles, judge, worst};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::num::NonZeroU64;
use std::process::ExitCode;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    v: u8,
    run: String,
    route: String,
    baseline: String,
    candidate: String,
    floor: NonZeroU64,
    max_delta_pp: String,
    streams: Vec<Stream>,
    #[serde(default, deserialize_with = "present")]
    p95: Option<Limit>,
    #[serde(default, deserialize_with = "present")]
    p99: Option<Limit>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Required,
    Report,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Limit {
    mode: Mode,
    max_increase_pct: String,
}

impl Limit {
    fn parse(&self) -> Result<(MaxP95IncreasePct, bool), u8> {
        Ok((
            self.max_increase_pct.parse().map_err(|_| 2u8)?,
            matches!(self.mode, Mode::Required),
        ))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stream {
    source: String,
    revision: String,
    expected: NonZeroU64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    v: u8,
    run: String,
    route: String,
    source: String,
    revision: String,
    seq: u64,
    #[serde(default, deserialize_with = "present")]
    status: Option<u16>,
    #[serde(default, deserialize_with = "present")]
    duration_ns: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    end: Option<bool>,
}

fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn evaluate(plan: &str, data: &str) -> Result<(u8, Value), u8> {
    let p: Plan = serde_json::from_str(plan).map_err(|_| 2u8)?;
    let margin: MaxDeltaPp = p.max_delta_pp.parse().map_err(|_| 2u8)?;
    let selected = Percentiles {
        p95: p.p95.as_ref().map(Limit::parse).transpose()?,
        p99: p.p99.as_ref().map(Limit::parse).transpose()?,
    };
    let timed = selected.p95.is_some() || selected.p99.is_some();
    let mut base_ns = Vec::new();
    let mut cand_ns = Vec::new();
    let tally = |s: &str| -> Result<RevisionTally, u8> {
        Ok(RevisionTally {
            revision: s.parse::<Revision>().map_err(|_| 2u8)?,
            observed: 0,
            http_5xx: 0,
        })
    };
    let mut base = tally(&p.baseline)?;
    let mut cand = tally(&p.candidate)?;
    if p.v != 1
        || p.baseline == p.candidate
        || p.run.parse::<RunId>().is_err()
        || p.route.parse::<Route>().is_err()
        || p.streams.len() > 512
    {
        return Err(2);
    }
    let mut inventory = BTreeMap::new();
    for s in &p.streams {
        if s.source.parse::<RunId>().is_err()
            || (s.revision != p.baseline && s.revision != p.candidate)
            || inventory
                .insert(s.source.as_str(), (s, 0u64, false))
                .is_some()
        {
            return Err(2);
        }
    }
    let expected = |revision: &str| {
        p.streams
            .iter()
            .filter(|s| s.revision == revision)
            .try_fold(0u64, |n, s| n.checked_add(s.expected.get()))
            .and_then(NonZeroU64::new)
            .ok_or(2u8)
    };
    let base_expected = expected(&p.baseline)?;
    let cand_expected = expected(&p.candidate)?;
    if !data.ends_with('\n') {
        return Err(3);
    }
    for line in data.lines() {
        if line.len() > 4096 {
            return Err(3);
        }
        let e: Record = serde_json::from_str(line).map_err(|_| 3u8)?;
        let (s, seen, done) = inventory.get_mut(e.source.as_str()).ok_or(3u8)?;
        if *done
            || e.v != 1
            || e.run != p.run
            || e.route != p.route
            || e.revision != s.revision
            || e.duration_ns.is_some_and(|ns| ns > i64::MAX as u64)
            || e.seq != *seen + 1
        {
            return Err(3);
        }
        match (e.status, e.end) {
            (Some(status @ 200..=599), None) if *seen < s.expected.get() => {
                let (side, durations) = if e.revision == p.baseline {
                    (&mut base, &mut base_ns)
                } else {
                    (&mut cand, &mut cand_ns)
                };
                if timed && status < 500 {
                    durations.push(e.duration_ns.ok_or(3u8)?);
                } else if !timed && e.duration_ns.is_some() {
                    return Err(3);
                }
                side.observed += 1;
                side.http_5xx += u64::from(status >= 500);
                *seen += 1;
            }
            (None, Some(true)) if *seen == s.expected.get() && e.duration_ns.is_none() => {
                *done = true
            }
            _ => return Err(3),
        }
    }
    if inventory.values().any(|(_, _, done)| !*done) {
        return Err(3);
    }
    let mut kind = judge(&base, &cand, p.floor, margin).kind();
    let obs = Observation {
        baseline: base,
        candidate: cand,
        baseline_durations: base_ns.into(),
        candidate_durations: cand_ns.into(),
        candidate_failures: Vec::new(),
    };
    let checks = selected.evaluate_counts(&obs, base_expected, cand_expected);
    if kind != Kind::Inconclusive {
        kind = kind.max(worst(checks.iter().filter(|c| c.required).map(|c| c.kind)));
    }
    let (code, status) = match kind {
        Kind::Pass => (0, "pass"),
        Kind::Regression => (1, "regression"),
        Kind::Inconclusive => (3, "inconclusive"),
    };
    let counts = |t: RevisionTally| json!({"revision":t.revision.as_str(),"observed":t.observed,"http_5xx":t.http_5xx});
    let mut output = json!({"v":1,"status":status,"run":p.run,"route":p.route,"baseline":counts(obs.baseline),"candidate":counts(obs.candidate),"floor":p.floor,"max_delta_pp":p.max_delta_pp});
    if timed {
        output.as_object_mut().ok_or(5u8)?.insert(
            "percentiles".to_owned(),
            json!(
                checks
                    .into_iter()
                    .map(PercentileOutput::from)
                    .collect::<Vec<_>>()
            ),
        );
    }
    Ok((code, output))
}

fn hold(code: u8) -> (u8, Value) {
    (
        code,
        json!({"v":1,"status":"inconclusive","reason":if code==2{"invalid_plan"}else{"incomplete_or_invalid_input"}}),
    )
}
fn decide(plan: &str, data: &str) -> (u8, Value) {
    evaluate(plan, data).unwrap_or_else(hold)
}
fn bounded(reader: impl Read, limit: u64) -> Option<String> {
    let mut buf = String::new();
    let n = reader.take(limit + 1).read_to_string(&mut buf).ok()?;
    (n as u64 <= limit).then_some(buf)
}
fn run() -> (u8, Value) {
    let Some(plan) = std::env::var_os("REVGATE_PLAN")
        .and_then(|path| std::fs::File::open(path).ok())
        .and_then(|f| bounded(f, 131072))
    else {
        return hold(2);
    };
    let data = match std::env::var_os("REVGATE_INPUT") {
        Some(path) => std::fs::File::open(path)
            .ok()
            .and_then(|f| bounded(f, 16 << 20)),
        None => bounded(io::stdin().lock(), 16 << 20),
    };
    data.map_or_else(|| hold(3), |data| decide(&plan, &data))
}
fn main() -> ExitCode {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(run());
    });
    let (code, output) = rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .unwrap_or_else(|_| hold(3));
    if writeln!(io::stdout().lock(), "{output}").is_err() {
        return ExitCode::from(5);
    }
    ExitCode::from(code)
}
#[cfg(test)]
mod tests {
    use super::*;
    const PLAN: &str = include_str!("pipeline/plan.json");
    const DATA: &str = include_str!("pipeline/events.ndjson");
    #[test]
    fn complete() {
        assert_eq!(decide(PLAN, DATA).0, 0);
        assert_eq!(
            decide(
                PLAN,
                &DATA
                    .replace("\"seq\":2,\"status\":200", "\"seq\":2,\"status\":503")
                    .replacen("503", "200", 1)
            )
            .0,
            1
        );
    }
    #[test]
    fn partial_inputs_hold() {
        for bad in [
            DATA.lines().take(5).collect::<Vec<_>>().join("\n") + "\n",
            DATA.repeat(2),
            DATA.replace("ci-42", "ci-41"),
            DATA.replace("uid1", "uid2"),
            DATA.replace("GET", "POST"),
            DATA.replace("\"seq\":2", "\"seq\":1"),
            DATA.replace("200", "0"),
            DATA.replace("true", "false"),
            DATA.replace("\"end\":true", "\"status\":null,\"end\":true"),
            DATA.replace("\"status\":200", "\"status\":200,\"end\":null"),
            DATA.trim_end().to_owned(),
            DATA.to_owned() + "invalid\n",
        ] {
            assert_eq!(decide(PLAN, &bad).0, 3, "{bad}");
        }
        assert_eq!(
            decide(&PLAN.replace("\"floor\": 2", "\"floor\": 3"), DATA).0,
            3
        );
    }
    #[test]
    fn invalid_plan_cannot_pass() {
        for bad in [
            PLAN.replace("uid1", "uid2"),
            PLAN.replace("blue", "green"),
            PLAN.replace("\"v\": 1", "\"v\": 2"),
            PLAN.replace("floor", "unknown"),
        ] {
            assert_eq!(decide(&bad, DATA).0, 2);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod latency_tests {
    use super::*;

    fn fixture(mode: &str, n: u64, tail: u64) -> (Value, String) {
        let mut p: Value = serde_json::from_str(include_str!("pipeline/plan.json")).unwrap();
        p["p95"] = json!({"mode":"required","max_increase_pct":"10"});
        p["p99"] = json!({"mode":mode,"max_increase_pct":"20"});
        let mut data = String::new();
        for (i, revision) in ["blue", "green"].iter().enumerate() {
            let count = n + i as u64;
            p["streams"][i]["expected"] = json!(count);
            let mut e = json!({"v":1,"run":"ci-42","route":"GET /checkout","source":p["streams"][i]["source"],"revision":revision});
            for seq in 1..=count {
                let slow = seq > count * 96 / 100;
                let ns = if i == 0 {
                    if slow { 300_000_000 } else { 100_000_000 }
                } else if slow {
                    tail
                } else {
                    110_000_000
                };
                e["seq"] = json!(seq);
                e["status"] = json!(200);
                e["duration_ns"] = json!(ns);
                data.push_str(&e.to_string());
                data.push('\n');
            }
            e.as_object_mut().unwrap().remove("duration_ns");
            e.as_object_mut().unwrap().remove("status");
            e["end"] = json!(true);
            e["seq"] = json!(count + 1);
            data.push_str(&e.to_string());
            data.push('\n');
        }
        (p, data)
    }

    #[test]
    fn pipeline_percentiles_have_independent_modes_and_exact_limits() {
        for (mode, tail, code) in [
            ("required", 360_000_000, 0),
            ("required", 360_000_001, 1),
            ("report", 450_000_000, 0),
        ] {
            let (p, data) = fixture(mode, 400, tail);
            let (exit, r) = decide(&p.to_string(), &data);
            assert_eq!(exit, code, "{r}");
            let checks = &r["percentiles"];
            assert_eq!(checks[0]["status"], "pass");
            assert_eq!(checks[0]["increase_pct"], 10.0);
            assert_eq!(checks[1]["candidate_count"], 401);
            assert_eq!(checks[1]["baseline_count"], 400);
            assert_eq!(checks[1]["candidate_ns"], tail);
            assert_eq!(checks[1]["required"], mode == "required");
            assert_eq!(
                checks[1]["status"],
                if tail > 360_000_000 {
                    "regression"
                } else {
                    "pass"
                }
            );
        }
    }

    #[test]
    fn duration_input_requires_complete_eligible_evidence() {
        let (p, data) = fixture("required", 368, 300_000_000);
        let plan = p.to_string();
        assert_eq!(decide(&plan, &data).0, 0);
        for bad in [
            data.replacen("\"duration_ns\":100000000,", "", 1),
            data.replacen("\"duration_ns\":100000000", "\"duration_ns\":null", 1),
            data.replacen("\"end\":true", "\"end\":true,\"duration_ns\":1", 1),
            data.trim_end().to_owned(),
        ] {
            assert_eq!(decide(&plan, &bad).0, 3);
        }
        let failed = data.replacen("\"status\":200", "\"status\":503", 1);
        let (exit, r) = decide(&plan, &failed);
        assert_eq!(exit, 3);
        assert_eq!(r["percentiles"][1]["baseline_count"], 367);
        assert_eq!(r["percentiles"][1]["reason"], "insufficient_samples");
        let mut advisory = p.clone();
        advisory["p99"]["mode"] = json!("report");
        assert_eq!(decide(&advisory.to_string(), &failed).0, 0);
        let mut bad = p;
        bad["p95"]["mode"] = json!("ignore");
        assert_eq!(decide(&bad.to_string(), &data).0, 2);
    }

    #[test]
    fn duration_input_is_opt_in_and_bound_to_the_run() {
        let (mut plan, data) = fixture("required", 400, 300_000_000);
        plan.as_object_mut().unwrap().remove("p95");
        let key = plan.to_string();
        let (code, output) = decide(&key, &data);
        assert_eq!(code, 0);
        assert_eq!(output["percentiles"].as_array().unwrap().len(), 1);
        assert_eq!(output["percentiles"][0]["percentile"], 99);
        assert_eq!(
            decide(&key, &data.replace("300000000", "9223372036854775808")).0,
            3
        );
        assert_eq!(decide(&key, &data.replacen("ci-42", "other", 1)).0, 3);
        assert_eq!(decide(&key, &data.replace("300000000", "0")).0, 0);
        plan.as_object_mut().unwrap().remove("p99");
        assert_eq!(decide(&plan.to_string(), &data).0, 3);
        let old = decide(
            include_str!("pipeline/plan.json"),
            include_str!("pipeline/events.ndjson"),
        );
        assert!(old.1.get("percentiles").is_none());
    }
}
