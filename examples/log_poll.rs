use revgate::domain::{Revision, Route, RunId};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::{
    env, fs,
    io::{self, Read, Write},
    path::PathBuf,
    process::ExitCode,
    time::{Duration, Instant},
};

const MAX: usize = 16 << 20;

#[derive(Deserialize)]
struct Inventory {
    v: u8,
    run: String,
    route: String,
    streams: Vec<Stream>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stream {
    source: String,
    revision: String,
    expected: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row<'a> {
    v: u8,
    run: &'a str,
    route: String,
    source: &'a str,
    revision: &'a str,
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

#[derive(Default)]
struct Snapshot {
    data: Vec<u8>,
    offset: usize,
    seen: u64,
    done: bool,
}
impl Snapshot {
    fn update(
        &mut self,
        buf: &[u8],
        source: &str,
        revision: &str,
        run: &str,
        route: &str,
        expected: u64,
    ) -> Result<bool, ()> {
        if !buf.starts_with(&self.data) || buf.len() > MAX {
            return Err(());
        }
        for line in buf
            .get(self.offset..)
            .ok_or(())?
            .split_inclusive(|c| *c == b'\n')
        {
            if self.done || line.len() > 4097 {
                return Err(());
            }
            if !line.ends_with(b"\n") {
                break;
            }
            let row: Row = serde_json::from_slice(line).map_err(|_| ())?;
            if row.v != 1
                || row.run != run
                || row.route != route
                || row.source != source
                || row.revision != revision
                || row.seq != self.seen + 1
            {
                return Err(());
            }
            match (row.status, row.end) {
                (Some(200..=599), None) if self.seen < expected => self.seen += 1,
                (None, Some(true)) if self.seen == expected => self.done = true,
                _ => return Err(()),
            }
            self.offset += line.len();
        }
        self.data
            .extend_from_slice(buf.get(self.data.len()..).ok_or(())?);
        Ok(self.done)
    }
}

fn read(path: PathBuf, budget: usize) -> Result<Vec<u8>, ()> {
    let meta = fs::symlink_metadata(&path).map_err(|_| ())?;
    if !meta.is_file() || meta.len() > budget as u64 {
        return Err(());
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .map_err(|_| ())?
        .take(budget as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| ())?;
    if data.len() > budget {
        return Err(());
    }
    Ok(data)
}
fn collect(
    dir: PathBuf,
    plan: Inventory,
    interval: Duration,
    timeout: Duration,
) -> Result<Vec<u8>, ()> {
    if plan.v != 1
        || plan.run.parse::<RunId>().is_err()
        || plan.route.parse::<Route>().is_err()
        || plan.streams.is_empty()
        || plan.streams.len() > 512
    {
        return Err(());
    }
    let mut ids = BTreeSet::new();
    let mut states = vec![];
    for stream in &plan.streams {
        if stream.source.parse::<RunId>().is_err()
            || stream.revision.parse::<Revision>().is_err()
            || stream.expected == 0
            || !ids.insert(&stream.source)
        {
            return Err(());
        }
        states.push(Snapshot::default());
    }
    let start = Instant::now();
    loop {
        let mut remaining = MAX;
        let mut done = true;
        for (s, state) in plan.streams.iter().zip(&mut states) {
            let bytes = read(dir.join(format!("{}.ndjson", s.source)), remaining)?;
            remaining -= bytes.len();
            done &= state.update(
                &bytes,
                &s.source,
                &s.revision,
                &plan.run,
                &plan.route,
                s.expected,
            )?;
        }
        if start.elapsed() >= timeout {
            return Err(());
        }
        if done {
            return Ok(states.into_iter().flat_map(|s| s.data).collect());
        }
        std::thread::sleep(interval.min(timeout.saturating_sub(start.elapsed())));
    }
}

fn setting(key: &str, default: u64, max: u64) -> Result<Duration, ()> {
    let ms = match env::var(key) {
        Ok(x) => x.parse().map_err(|_| ())?,
        Err(env::VarError::NotPresent) => default,
        _ => return Err(()),
    };
    if !(100..=max).contains(&ms) {
        return Err(());
    }
    Ok(Duration::from_millis(ms))
}
fn run() -> Result<Vec<u8>, ()> {
    let dir = env::var_os("REVGATE_LOG_DIR").ok_or(())?;
    let path = env::var_os("REVGATE_PLAN").ok_or(())?;
    let plan = serde_json::from_slice(&read(path.into(), 131072)?).map_err(|_| ())?;
    let interval = setting("REVGATE_POLL_MS", 1000, 60000)?;
    let timeout = setting("REVGATE_TIMEOUT_MS", 20000, 300000)?;
    collect(dir.into(), plan, interval, timeout)
}
fn main() -> ExitCode {
    let Ok(records) = run() else {
        eprintln!("Log collection incomplete or invalid. Hold promotion.");
        return ExitCode::from(3);
    };
    if io::stdout().lock().write_all(&records).is_err() {
        return ExitCode::from(5);
    }
    ExitCode::SUCCESS
}
#[cfg(test)]
mod tests {
    use super::*;
    const EVENT: &str = "{\"v\":1,\"run\":\"run\",\"route\":\"GET /\",\"source\":\"uid.app.0\",\"revision\":\"green\",\"seq\":1,\"status\":200}\n";
    const END: &str = "{\"v\":1,\"run\":\"run\",\"route\":\"GET /\",\"source\":\"uid.app.0\",\"revision\":\"green\",\"seq\":2,\"end\":true}\n";
    fn feed(s: &mut Snapshot, txt: &str) -> Result<bool, ()> {
        s.update(txt.as_bytes(), "uid.app.0", "green", "run", "GET /", 1)
    }
    #[test]
    fn complete_only_once() {
        let mut s = Snapshot::default();
        assert_eq!(feed(&mut s, "{"), Ok(false));
        assert_eq!(feed(&mut s, EVENT), Ok(false));
        assert_eq!(feed(&mut s, EVENT), Ok(false));
        let all = format!("{EVENT}{END}");
        assert_eq!(feed(&mut s, &all), Ok(true));
        assert_eq!(s.data, all.as_bytes());
    }
    #[test]
    fn rejects_changes() {
        for bad in [
            EVENT.replace("200", "500"),
            String::new(),
            format!("{EVENT}{EVENT}"),
            format!("{EVENT}{END}x"),
        ] {
            let mut s = Snapshot::default();
            assert_eq!(feed(&mut s, EVENT), Ok(false));
            assert!(feed(&mut s, &bad).is_err());
        }
    }
    #[test]
    fn rejects_gaps_and_restarts() {
        for bad in [
            END.to_owned(),
            EVENT.replace("app.0", "app.1"),
            EVENT.replace("green", "blue"),
            EVENT.replace("GET", "POST"),
            EVENT.replace("200", "0"),
            EVENT.replace("200", "200,\"token\":1"),
        ] {
            assert!(feed(&mut Snapshot::default(), &bad).is_err());
        }
    }
}
