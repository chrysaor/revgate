use revgate::domain::{Revision, Route, RunId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    io::{Read, Write},
    path::Path,
    process::ExitCode,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    v: u8,
    run: String,
    revision: String,
    route: String,
    source: String,
    profile: String,
    start: u64,
    end: u64,
    expected: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    v: u8,
    run: String,
    revision: String,
    route: String,
    seq: u64,
    at: u64,
    status: u16,
    duration_us: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct End {
    v: u8,
    run: String,
    revision: String,
    route: String,
    seq: u64,
    end: bool,
}

fn snapshot(plan: &str, data: &str, now: u64) -> Option<Value> {
    let p: Plan = serde_json::from_str(plan).ok()?;
    p.revision.parse::<Revision>().ok()?;
    p.run.parse::<RunId>().ok()?;
    p.source.parse::<RunId>().ok()?;
    p.profile.parse::<RunId>().ok()?;
    p.route.parse::<Route>().ok()?;
    if p.v != 1 || p.expected == 0 || p.start >= p.end || p.end > now || !data.ends_with('\n') {
        return None;
    }
    let mut lines = data.lines();
    let mut errors = 0u64;
    let mut bins = BTreeMap::<u64, u64>::new();
    for seq in 1..=p.expected {
        let line = lines.next()?;
        if line.len() > 4096 {
            return None;
        }
        let e: Reply = serde_json::from_str(line).ok()?;
        if e.v != 1
            || e.run != p.run
            || e.revision != p.revision
            || e.route != p.route
            || e.seq != seq
            || !(p.start..p.end).contains(&e.at)
            || !(200..=599).contains(&e.status)
            || e.duration_us == u64::MAX
        {
            return None;
        }
        if e.status >= 500 {
            errors += 1;
        } else {
            *bins.entry(e.duration_us).or_default() += 1;
        }
    }
    let line = lines.next()?;
    if line.len() > 4096 || lines.next().is_some() {
        return None;
    }
    let end: End = serde_json::from_str(line).ok()?;
    if !end.end
        || end.seq != p.expected.checked_add(1)?
        || end.v != 1
        || end.run != p.run
        || end.revision != p.revision
        || end.route != p.route
    {
        return None;
    }
    let mut output = serde_json::to_value(p).ok()?;
    let fields = output.as_object_mut()?;
    fields.insert(
        "bins".to_owned(),
        json!(bins.into_iter().collect::<Vec<_>>()),
    );
    fields.insert("format".to_owned(), json!("exact_us"));
    fields.insert("errors".to_owned(), json!(errors));
    Some(output)
}

fn publish(dest: &Path, body: &Value) -> std::io::Result<()> {
    let staging = dest.with_file_name(format!(".revgate-{}.tmp", std::process::id()));
    if staging == dest {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut file = File::create_new(&staging)?;
    let result = (|| {
        writeln!(file, "{body}")?;
        file.sync_all()?;
        drop(file);
        fs::hard_link(&staging, dest)
    })();
    let _ = fs::remove_file(staging);
    result
}

fn read(key: &str, cap: u64) -> Option<String> {
    let f = File::open(env::var_os(key)?).ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let mut s = String::new();
    let n = f.take(cap + 1).read_to_string(&mut s).ok()?;
    (n as u64 <= cap).then_some(s)
}
fn run() -> Option<Value> {
    let plan = read("REVGATE_CAPTURE_PLAN", 131072)?;
    let events = read("REVGATE_EVENTS", 16 << 20)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    snapshot(&plan, &events, now)
}
fn main() -> ExitCode {
    let Some(path) = env::var_os("REVGATE_SNAPSHOT") else {
        return ExitCode::from(2);
    };
    let Some(body) = run() else {
        eprintln!("Incomplete or invalid capture. No snapshot saved.");
        return ExitCode::from(3);
    };
    if publish(Path::new(&path), &body).is_err() {
        eprintln!("Cannot create new snapshot. Check destination and permissions.");
        return ExitCode::from(5);
    }
    ExitCode::SUCCESS
}
#[cfg(test)]
mod tests {
    use super::*;
    const PLAN: &str = include_str!("snapshot/plan.json");
    const EVENTS: &str = include_str!("snapshot/events.ndjson");
    #[test]
    fn does_not_keep_request_data() {
        let data = snapshot(PLAN, EVENTS, 200).unwrap_or_default();
        assert_eq!(data["bins"], serde_json::json!([[100000, 2]]));
        assert_eq!(data["errors"], 1);
        assert_eq!(data["expected"], 3);
        assert!(data.get("seq").is_none());
    }
    #[test]
    fn rejects_partial_runs() {
        for bad in [
            EVENTS.repeat(2),
            EVENTS.trim().to_owned(),
            EVENTS.replace("blue", "green"),
            EVENTS.replace("run-7", "other"),
            EVENTS.replace("101", "201"),
            EVENTS.replace("\"seq\":2", "\"seq\":1"),
            EVENTS.lines().take(3).collect::<Vec<_>>().join("\n") + "\n",
            EVENTS.replace("200,", "200,\"token\":0,"),
        ] {
            assert!(snapshot(PLAN, &bad, 200).is_none());
        }
        assert!(snapshot(PLAN, EVENTS, 199).is_none());
    }
}

#[test]
fn does_not_overwrite_prior_run() -> std::io::Result<()> {
    let dir = std::env::temp_dir().join(format!("revgate-capture-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let dest = dir.join("baseline.json");
    publish(&dest, &json!(1))?;
    assert!(publish(&dest, &json!(2)).is_err());
    assert_eq!(fs::read_to_string(&dest)?, "1\n");
    fs::remove_file(dest)?;
    fs::remove_dir(dir)
}
