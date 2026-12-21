use revgate::domain::{MaxDeltaPp, Revision, RevisionTally, Route, RunId};
use revgate::verdict::{Kind, judge};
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
    if [&p.baseline, &p.candidate]
        .into_iter()
        .any(|r| !p.streams.iter().any(|s| s.revision == *r))
    {
        return Err(2);
    }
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
            || e.seq != *seen + 1
        {
            return Err(3);
        }
        match (e.status, e.end) {
            (Some(status @ 200..=599), None) if *seen < s.expected.get() => {
                let side = if e.revision == p.baseline {
                    &mut base
                } else {
                    &mut cand
                };
                side.observed += 1;
                side.http_5xx += u64::from(status >= 500);
                *seen += 1;
            }
            (None, Some(true)) if *seen == s.expected.get() => *done = true,
            _ => return Err(3),
        }
    }
    if inventory.values().any(|(_, _, done)| !*done) {
        return Err(3);
    }
    let (code, status) = match judge(&base, &cand, p.floor, margin).kind() {
        Kind::Pass => (0, "pass"),
        Kind::Regression => (1, "regression"),
        Kind::Inconclusive => (3, "inconclusive"),
    };
    let counts = |t: RevisionTally| json!({"revision":t.revision.as_str(),"observed":t.observed,"http_5xx":t.http_5xx});
    Ok((
        code,
        json!({"v":1,"status":status,"run":p.run,"route":p.route,"baseline":counts(base),"candidate":counts(cand),"floor":p.floor,"max_delta_pp":p.max_delta_pp}),
    ))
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
