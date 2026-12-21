//! Finite run validation and comparison without a store.
use crate::domain::{
    MaxDeltaPp, MaxP95IncreasePct, Observation, Revision, RevisionTally, Route, RunId,
};
use crate::report::PercentileOutput;
use crate::verdict::{Kind, Percentiles, judge, worst};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, num::NonZeroU64};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Window {
    run: String,
    start: u64,
    end: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    v: u8,
    run: String,
    start: u64,
    end: u64,
    max_age_s: NonZeroU64,
    route: String,
    profile: String,
    baseline: String,
    candidate: String,
    floor: NonZeroU64,
    max_delta_pp: String,
    streams: Vec<Stream>,
    #[serde(default, deserialize_with = "present")]
    history: Option<Window>,
    #[serde(default, deserialize_with = "present")]
    p95: Option<Limit>,
    #[serde(default, deserialize_with = "present")]
    p99: Option<Limit>,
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
struct Limit {
    mode: Mode,
    max_increase_pct: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Required,
    Report,
}
impl Limit {
    fn parse(&self) -> Result<(MaxP95IncreasePct, bool), u8> {
        Ok((
            self.max_increase_pct.parse().map_err(|_| 2u8)?,
            matches!(self.mode, Mode::Required),
        ))
    }
}
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    v: u8,
    run: String,
    profile: String,
    route: String,
    revision: String,
    source: String,
    seq: u64,
    #[serde(default, deserialize_with = "present")]
    at: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    status: Option<u16>,
    #[serde(default, deserialize_with = "present")]
    duration_ns: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    end: Option<bool>,
}

pub(crate) struct Run {
    p: Plan,
    streams: BTreeMap<String, (bool, NonZeroU64)>,
    margin: MaxDeltaPp,
    limits: Percentiles,
    base: Revision,
    cand: Revision,
}
#[derive(Default)]
struct Side {
    n: u64,
    errors: u64,
    ns: Vec<u64>,
}
pub(crate) enum Outcome {
    Verdict(u8, Value),
    Snapshot(String),
}
impl Run {
    pub(crate) fn parse(raw: &str) -> Result<Self, u8> {
        let p: Plan = serde_json::from_str(raw).map_err(|_| 2u8)?;
        let token = |s: &str| s.parse::<RunId>().map_err(|_| 2u8);
        token(&p.profile)?;
        token(&p.run)?;
        p.route.parse::<Route>().map_err(|_| 2u8)?;
        let base = p.baseline.parse().map_err(|_| 2u8)?;
        let cand = p.candidate.parse().map_err(|_| 2u8)?;
        let margin = p.max_delta_pp.parse().map_err(|_| 2u8)?;
        let limits = Percentiles {
            p95: p.p95.as_ref().map(Limit::parse).transpose()?,
            p99: p.p99.as_ref().map(Limit::parse).transpose()?,
        };
        if p.v != 2 || p.start >= p.end || !(2..=512).contains(&p.streams.len()) {
            return Err(2);
        }
        if let Some(h) = &p.history {
            token(&h.run)?;
            if h.run == p.run
                || h.end > p.start
                || h.end.checked_sub(h.start) != Some(p.end - p.start)
            {
                return Err(2);
            }
        }
        let mut streams = BTreeMap::new();
        for s in &p.streams {
            token(&s.source)?;
            let blue = match s.revision.as_str() {
                r if r == p.baseline => true,
                r if r == p.candidate => false,
                _ => return Err(2),
            };
            if streams
                .insert(s.source.clone(), (blue, s.expected))
                .is_some()
            {
                return Err(2);
            }
        }
        let sides = streams
            .values()
            .map(|(base, _)| *base)
            .collect::<std::collections::BTreeSet<_>>();
        if sides.len() != 2 {
            return Err(2);
        }
        Ok(Self {
            p,
            streams,
            margin,
            limits,
            base,
            cand,
        })
    }

    pub(crate) fn sources(&self, capture: bool) -> impl Iterator<Item = (&str, u64)> {
        self.streams
            .iter()
            .filter(move |(_, (base, _))| {
                if capture {
                    *base
                } else {
                    self.p.history.is_none() || !*base
                }
            })
            .map(|(source, (_, n))| (source.as_str(), n.get()))
    }

    fn window(&self) -> Window {
        Window {
            run: self.p.run.clone(),
            start: self.p.start,
            end: self.p.end,
        }
    }
    fn header(&self, w: &Window) -> String {
        json!({"v":2,"window":w,"profile":self.p.profile,"route":self.p.route,"revision":self.p.baseline,"unit":"ns"}).to_string()
    }
    pub(crate) fn evaluate(
        &self,
        data: &str,
        history: Option<&str>,
        capture: bool,
        now: u64,
    ) -> Result<Outcome, u8> {
        let p = &self.p;
        let fresh = |end: u64| {
            now.checked_sub(end)
                .is_some_and(|age| age <= p.max_age_s.get())
        };
        if !fresh(p.end) {
            return Err(3);
        }
        let current = self.window();
        let old = match (&p.history, history, capture) {
            (Some(w), Some(text), false) => {
                let (header, events) = text.split_once('\n').ok_or(3u8)?;
                if !fresh(w.end) || header != self.header(w) {
                    return Err(3);
                }
                Some((w, events))
            }
            (None, None, _) => None,
            _ => return Err(2),
        };
        let (blue, green) = self.complete_populations(&current, data, old, capture)?;
        if capture {
            if blue.n < p.floor.get() {
                return Err(3);
            }
            return Ok(Outcome::Snapshot(format!(
                "{}\n{data}",
                self.header(&current)
            )));
        }
        self.compare_populations(current, blue, green)
    }

    fn complete_populations(
        &self,
        current: &Window,
        data: &str,
        old: Option<(&Window, &str)>,
        capture: bool,
    ) -> Result<(Side, Side), u8> {
        let p = &self.p;
        let timed = self.limits.p95.is_some() || self.limits.p99.is_some();
        let mut blue = Side::default();
        let mut green = Side::default();
        let mut progress = BTreeMap::new();
        for (w, records, archived) in old
            .map(|(w, s)| (w, s, true))
            .into_iter()
            .chain([(current, data, false)])
        {
            if !records.ends_with('\n') {
                return Err(3);
            }
            for line in records.lines() {
                if !(1..=4096).contains(&line.len()) {
                    return Err(3);
                }
                let e: Event = serde_json::from_str(line).map_err(|_| 3u8)?;
                let (base, total) = *self.streams.get(&e.source).ok_or(3u8)?;
                if (capture && !base) || (old.is_some() && base != archived) {
                    return Err(3);
                }
                let revision = if base { &p.baseline } else { &p.candidate };
                let (seen, done) = progress.entry(e.source).or_insert((0u64, false));
                if (*done, e.v, &e.run, &e.profile, &e.route, &e.revision, e.seq)
                    != (false, 2, &w.run, &p.profile, &p.route, revision, *seen + 1)
                {
                    return Err(3);
                }
                match (e.status, e.end, e.at) {
                    (Some(status @ 200..=599), None, Some(at))
                        if (w.start..w.end).contains(&at) =>
                    {
                        let side = if base { &mut blue } else { &mut green };
                        if e.duration_ns.is_some_and(|n| i64::try_from(n).is_err()) {
                            return Err(3);
                        }
                        if status >= 500 {
                            side.errors += 1;
                        } else if timed {
                            side.ns.push(e.duration_ns.ok_or(3u8)?);
                        }
                        side.n += 1;
                        *seen += 1;
                    }
                    (None, Some(true), None) if (*seen, e.duration_ns) == (total.get(), None) => {
                        *done = true
                    }
                    _ => return Err(3),
                }
            }
        }
        for (source, (base, _)) in &self.streams {
            if (!capture || *base) && !matches!(progress.get(source), Some((_, true))) {
                return Err(3);
            }
        }
        Ok((blue, green))
    }

    fn compare_populations(&self, current: Window, blue: Side, green: Side) -> Result<Outcome, u8> {
        let p = &self.p;
        let obs = Observation {
            baseline: RevisionTally {
                revision: self.base.clone(),
                observed: blue.n,
                http_5xx: blue.errors,
            },
            candidate: RevisionTally {
                revision: self.cand.clone(),
                observed: green.n,
                http_5xx: green.errors,
            },
            baseline_durations: blue.ns.into(),
            candidate_durations: green.ns.into(),
            candidate_failures: Vec::new(),
        };
        let rate = judge(&obs.baseline, &obs.candidate, p.floor, self.margin).kind();
        let checks = self.limits.evaluate_counts(
            &obs,
            blue.n.try_into().map_err(|_| 3u8)?,
            green.n.try_into().map_err(|_| 3u8)?,
        );
        let kind = match rate {
            Kind::Inconclusive => Kind::Inconclusive,
            _ => rate.max(worst(checks.iter().filter(|c| c.required).map(|c| c.kind))),
        };
        let (code, status) = match kind {
            Kind::Pass => (0, "pass"),
            Kind::Regression => (1, "regression"),
            Kind::Inconclusive => (3, "inconclusive"),
        };
        let counts = |t: &RevisionTally| json!({"revision":t.revision.as_str(),"observed":t.observed,"http_5xx":t.http_5xx});
        Ok(Outcome::Verdict(
            code,
            json!({
                "v":2,"source":"pipeline","run":p.run,"profile":p.profile,"window":current,
                "history":p.history,"route":p.route,"status":status,"floor":p.floor,
                "baseline":counts(&obs.baseline),"candidate":counts(&obs.candidate),
                "max_delta_pp":p.max_delta_pp,"max_age_s":p.max_age_s,
                "percentiles":checks.into_iter().map(PercentileOutput::from).collect::<Vec<_>>()
            }),
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod pipeline_tests {
    use super::*;
    #[test]
    fn freshness_and_history_boundaries() {
        let mut p = json!({"v":2,"run":"a","start":20,"end":30,"max_age_s":10,"route":"GET /","profile":"one","baseline":"b","candidate":"c","floor":1,"max_delta_pp":"0","streams":[{"source":"b","revision":"b","expected":1},{"source":"c","revision":"c","expected":1}]});
        let run = Run::parse(&p.to_string()).unwrap();
        let records = |s: &str, at: u64| {
            let row = json!({"v":2,"run":"a","source":s,"revision":s,"profile":"one","route":"GET /","seq":1,"status":200,"at":at});
            let last = json!({"v":2,"run":"a","source":s,"revision":s,"profile":"one","route":"GET /","seq":2,"end":true});
            format!("{row}\n{last}\n")
        };
        let b = records("b", 20);
        let c = records("c", 29);
        let all = format!("{b}{c}");
        assert!(matches!(
            run.evaluate(&all, None, false, 40),
            Ok(Outcome::Verdict(0, _))
        ));
        for now in [29, 41] {
            assert!(run.evaluate(&all, None, false, now).is_err());
        }
        assert!(run.evaluate(&records("b", 19), None, true, 30).is_err());
        assert!(run.evaluate(&b, None, true, 30).is_ok());
        assert!(run.evaluate(&all, None, true, 30).is_err());
        assert!(run.evaluate(&c, None, true, 30).is_err());
        for history in [
            json!({"run":"a","start":10,"end":20}),
            json!({"run":"z","start":11,"end":21}),
            json!({"run":"z","start":11,"end":20}),
            json!({"run":"z","start":9,"end":20}),
            json!({"run":"z","start":20,"end":10}),
        ] {
            p["history"] = history;
            assert!(matches!(Run::parse(&p.to_string()), Err(2)), "{p}");
        }
        p["history"] = json!({"run":"z","start":10,"end":20});
        let replay = Run::parse(&p.to_string()).unwrap();
        let header = replay.header(replay.p.history.as_ref().unwrap());
        let old = |data: &str| {
            format!(
                "{header}\n{}",
                data.replace("\"a\"", "\"z\"")
                    .replace(":20,", ":10,")
                    .replace(":29", ":19")
            )
        };
        assert!(replay.evaluate(&c, Some(&old(&b)), false, 30).is_ok());
        assert!(replay.evaluate(&b, Some(&old(&c)), false, 30).is_err());
        assert!(
            replay
                .evaluate(&all, Some(&format!("{header}\n")), false, 30)
                .is_err()
        );
        p["history"] = json!({"run":"z","start":9,"end":19});
        assert!(Run::parse(&p.to_string()).is_ok());
        p["streams"] = json!([{"source":"b","revision":"b","expected":1},{"source":"b","revision":"c","expected":1}]);
        assert!(Run::parse(&p.to_string()).is_err());
        p["streams"]=Value::Array((0..513).map(|i|json!({"source":i.to_string(),"revision":if i==0{"b"}else{"c"},"expected":1})).collect());
        assert!(Run::parse(&p.to_string()).is_err());
    }
}
