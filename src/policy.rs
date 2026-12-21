//! Offline evaluation of a fixed, fully enumerated run.
use crate::domain::{
    MaxDeltaPp, MaxP95IncreasePct, Observation, Revision, RevisionTally, Route, Routes, RunId,
};
use crate::verdict::{Kind, Percentiles, judge};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::num::NonZeroU64;

fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "lowercase")]
enum Disabled {
    Disabled,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(untagged, deny_unknown_fields)]
enum Rule<T> {
    Off(Disabled),
    Required { required: T },
    Advisory { advisory: T },
}
impl<T> Rule<T> {
    fn limit(&self) -> Option<&T> {
        match self {
            Self::Required { required: x } | Self::Advisory { advisory: x } => Some(x),
            Self::Off(_) => None,
        }
    }
    fn required(&self) -> bool {
        matches!(self, Self::Required { .. })
    }
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Limits {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    max_ns: Option<u64>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    increase_pct: Option<String>,
}
impl Limits {
    fn relative(&self) -> Option<MaxP95IncreasePct> {
        self.increase_pct.as_deref().unwrap_or("0").parse().ok()
    }
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Rules {
    floor: NonZeroU64,
    max_age_s: NonZeroU64,
    http_5xx: Rule<String>,
    p95: Rule<Limits>,
    p99: Rule<Limits>,
}
impl Rules {
    fn valid(&self) -> bool {
        (self.http_5xx.required() || self.p95.required() || self.p99.required())
            && self
                .http_5xx
                .limit()
                .is_none_or(|x| x.parse::<MaxDeltaPp>().is_ok())
            && [&self.p95, &self.p99].iter().all(|rule| {
                rule.limit().is_none_or(|x| {
                    (x.max_ns.is_some() || x.increase_pct.is_some()) && x.relative().is_some()
                })
            })
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Target {
    route: String,
    expected: NonZeroU64,
    #[serde(default, deserialize_with = "present")]
    rules: Option<Rules>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    v: u8,
    run: String,
    baseline: String,
    candidate: String,
    rules: Rules,
    routes: Vec<Target>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Side {
    observed: u64,
    http_5xx: u64,
    #[serde(default)]
    durations_ns: Vec<u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    route: String,
    baseline: Side,
    candidate: Side,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sample {
    v: u8,
    run: String,
    baseline: String,
    candidate: String,
    end: NonZeroU64,
    routes: Vec<Pair>,
}

impl Plan {
    fn resolve(mut self) -> Option<Self> {
        if self.v != 1 || self.baseline == self.candidate || !self.rules.valid() {
            return None;
        }
        self.run.parse::<RunId>().ok()?;
        self.baseline.parse::<Revision>().ok()?;
        self.candidate.parse::<Revision>().ok()?;
        let names = self
            .routes
            .iter()
            .map(|t| t.route.parse::<Route>())
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        Routes::new(names).ok()?;
        self.routes.sort_by(|a, b| a.route.cmp(&b.route));
        for target in &mut self.routes {
            let rules = target.rules.get_or_insert_with(|| self.rules.clone());
            if !rules.valid()
                || target.expected < rules.floor
                || target.route.contains("${")
                || target.route.contains("$(")
            {
                return None;
            }
        }
        Some(self)
    }
    fn evaluate(&self, mut sample: Sample, now: u64) -> Option<(Kind, Vec<Value>)> {
        if sample.v != 1
            || self.run != sample.run
            || self.baseline != sample.baseline
            || self.candidate != sample.candidate
            || sample.routes.len() != self.routes.len()
        {
            return None;
        }
        let age = now.checked_sub(sample.end.get())?;
        sample.routes.sort_by(|a, b| a.route.cmp(&b.route));
        let mut rows = Vec::new();
        let mut overall = None;
        for (t, p) in self.routes.iter().zip(sample.routes) {
            let r = t.rules.as_ref()?;
            if p.route != t.route || age > r.max_age_s.get() {
                return None;
            }
            let tally = |revision: &str, s: &Side| {
                if s.observed != t.expected.get()
                    || s.durations_ns.len() as u64 > s.observed.checked_sub(s.http_5xx)?
                {
                    return None;
                }
                Some(RevisionTally {
                    revision: revision.parse().ok()?,
                    observed: s.observed,
                    http_5xx: s.http_5xx,
                })
            };
            let obs = Observation {
                baseline: tally(&self.baseline, &p.baseline)?,
                candidate: tally(&self.candidate, &p.candidate)?,
                candidate_failures: Vec::new(),
                baseline_durations: p.baseline.durations_ns.into(),
                candidate_durations: p.candidate.durations_ns.into(),
            };
            let (kind, row) = r.check(&obs, t)?;
            rows.push(row);
            overall = Some(kind.max(overall.unwrap_or(kind)));
        }
        Some((overall?, rows))
    }
}
fn status(k: Kind) -> (&'static str, u8) {
    match k {
        Kind::Pass => ("pass", 0),
        Kind::Regression => ("regression", 1),
        Kind::Inconclusive => ("inconclusive", 3),
    }
}
impl Rules {
    fn check(&self, obs: &Observation, t: &Target) -> Option<(Kind, Value)> {
        let mut row = serde_json::Map::new();
        row.insert("route".into(), json!(t.route));
        let mut required = Vec::new();
        let mut record = |name: &str, mandatory: bool, k: Kind| {
            row.insert(name.into(), json!(status(k).0));
            if mandatory {
                required.push(k)
            }
        };
        if let Some(delta) = self.http_5xx.limit() {
            record(
                "http_5xx",
                self.http_5xx.required(),
                judge(
                    &obs.baseline,
                    &obs.candidate,
                    self.floor,
                    delta.parse().ok()?,
                )
                .kind(),
            );
        }
        let spec = |rule: &Rule<Limits>| Some((rule.limit()?.relative()?, rule.required()));
        let percentiles = Percentiles {
            p95: spec(&self.p95),
            p99: spec(&self.p99),
        };
        for check in percentiles.evaluate(obs, t.expected) {
            let (name, limit) = match check.percentile {
                95 => ("p95", self.p95.limit()?),
                99 => ("p99", self.p99.limit()?),
                _ => return None,
            };
            let k = match (check.kind, check.candidate_ns) {
                (Kind::Inconclusive, _) | (_, None) => Kind::Inconclusive,
                (_, Some(ns)) if limit.max_ns.is_some_and(|max| ns > max) => Kind::Regression,
                _ if limit.increase_pct.is_some() => check.kind,
                _ => Kind::Pass,
            };
            record(name, check.required, k);
        }
        Some((required.into_iter().max()?, Value::Object(row)))
    }
}

fn decode(text: &str, yaml: bool) -> Option<Plan> {
    if text.len() > 65536 {
        return None;
    }
    if !yaml {
        return serde_json::from_str(text).ok();
    }
    #[cfg(feature = "policy-yaml")]
    {
        if text.contains(['&', '*', '!']) {
            return None;
        }
        serde_saphyr::from_str(text).ok()
    }
    #[cfg(not(feature = "policy-yaml"))]
    None
}

/// Validate a policy or judge its separately supplied evidence at a Unix second.
pub fn run(text: &str, yaml: bool, evidence: Option<&str>, now: u64) -> (Value, u8) {
    let Some(plan) = decode(text, yaml).and_then(Plan::resolve) else {
        return (json!({"status":"invalid_policy"}), 2);
    };
    let Ok(bytes) = serde_json::to_vec(&plan) else {
        return (json!({"status":"invalid_policy"}), 2);
    };
    let fingerprint = format!("{:x}", Sha256::digest(bytes));
    let Some(data) = evidence else {
        return (
            json!({"status":"valid","fingerprint":fingerprint,"resolved":plan}),
            0,
        );
    };
    let result = if data.len() <= 524288 {
        serde_json::from_str(data)
            .ok()
            .and_then(|s| plan.evaluate(s, now))
    } else {
        None
    };
    let (kind, rows) = result.unwrap_or((Kind::Inconclusive, Vec::new()));
    let (label, code) = status(kind);
    (
        json!({"status":label,"fingerprint":fingerprint,"routes":rows}),
        code,
    )
}
