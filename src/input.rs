//! Bounded, local-only input for the pipeline command.
use crate::cli::PipelineArgs;
use crate::evidence::{Outcome, Run};
use serde_json::json;
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX: usize = 16_777_216;
const MAX_SNAPSHOT: usize = 16_781_312;
fn read(reader: impl Read, cap: usize) -> Result<String, u8> {
    let mut text = String::new();
    let n = reader
        .take(cap as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|_| 3u8)?;
    if n > cap {
        return Err(3);
    }
    Ok(text)
}
fn file(path: &Path, cap: usize) -> Result<String, u8> {
    let meta = fs::symlink_metadata(path).map_err(|_| 3u8)?;
    if !meta.is_file() {
        return Err(3);
    }
    read(File::open(path).map_err(|_| 3u8)?, cap)
}

struct Log<'a> {
    source: &'a str,
    path: std::path::PathBuf,
    original: fs::Metadata,
    lines: u64,
    previous: String,
}

impl Log<'_> {
    fn update(&mut self, budget: &mut usize) -> Result<bool, u8> {
        let data = file(&self.path, *budget)?;
        let meta = fs::symlink_metadata(&self.path).map_err(|_| 3u8)?;
        #[cfg(unix)]
        let identity = |m: &fs::Metadata| {
            use std::os::unix::fs::MetadataExt;
            Ok::<_, u8>((m.dev(), m.ino()))
        };
        #[cfg(not(unix))]
        let identity = |m: &fs::Metadata| m.created().map_err(|_| 3u8);
        if identity(&meta)? != identity(&self.original)? {
            return Err(3);
        }
        let fresh = data.strip_prefix(&self.previous).ok_or(3u8)?;
        *budget = budget.checked_sub(data.len()).ok_or(3u8)?;
        if !fresh.is_empty() {
            self.previous = data;
            return Ok(false);
        }
        if !data.ends_with('\n') {
            return Ok(false);
        }
        match (data.lines().count() as u64).cmp(&self.lines) {
            std::cmp::Ordering::Less => return Ok(false),
            std::cmp::Ordering::Greater => return Err(3),
            std::cmp::Ordering::Equal => {}
        }
        #[derive(serde::Deserialize)]
        struct Origin {
            source: String,
        }
        for line in data.lines() {
            if serde_json::from_str::<Origin>(line)
                .map_err(|_| 3u8)?
                .source
                != self.source
            {
                return Err(3);
            }
        }
        Ok(true)
    }
}
#[cfg(unix)]
struct TimedStdin<'a> {
    input: io::StdinLock<'a>,
    deadline: Instant,
}

#[cfg(unix)]
impl Read for TimedStdin<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use rustix::event::{PollFd, PollFlags, poll};
        let mut fds = [PollFd::new(&self.input, PollFlags::IN)];
        let timeout = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or(io::ErrorKind::TimedOut)?
            .try_into()
            .map_err(|_| io::ErrorKind::InvalidInput)?;
        if poll(&mut fds, Some(&timeout))? == 0 {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.deadline
            .checked_duration_since(Instant::now())
            .ok_or(io::ErrorKind::TimedOut)?;
        Ok(rustix::io::read(&self.input, buf)?)
    }
}

fn poll(
    dir: &Path,
    run: &Run,
    capture: bool,
    interval: Duration,
    deadline: Instant,
) -> Result<String, u8> {
    let mut states = Vec::new();
    for (source, count) in run.sources(capture) {
        let path = dir.join(format!("{source}.ndjson"));
        let original = fs::symlink_metadata(&path).map_err(|_| 3u8)?;
        states.push(Log {
            source,
            path,
            original,
            lines: count.checked_add(1).ok_or(3u8)?,
            previous: String::new(),
        });
    }
    loop {
        let mut remaining = MAX;
        let mut stable = true;
        for state in &mut states {
            deadline.checked_duration_since(Instant::now()).ok_or(3u8)?;
            stable &= state.update(&mut remaining)?;
        }
        if stable {
            return Ok(states.into_iter().map(|s| s.previous).collect());
        }
        std::thread::sleep(interval.min(deadline.saturating_duration_since(Instant::now())));
    }
}
fn collect(args: PipelineArgs, deadline: Instant) -> Result<Outcome, u8> {
    let run = Run::parse(&file(&args.plan, 131072)?)?;
    let capture = args.capture.is_some();
    let data = match (args.input, args.log_dir) {
        (Some(path), None) => file(&path, MAX)?,
        (None, Some(dir)) => poll(
            &dir,
            &run,
            capture,
            Duration::from_millis(args.poll_ms),
            deadline,
        )?,
        (None, None) => {
            let input = io::stdin().lock();
            #[cfg(unix)]
            let input = TimedStdin { input, deadline };
            read(input, MAX)?
        }
        _ => return Err(2),
    };
    let history = args
        .baseline_file
        .as_deref()
        .map(|path| file(path, MAX_SNAPSHOT))
        .transpose()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| 3u8)?
        .as_secs();
    let outcome = run.evaluate(&data, history.as_deref(), capture, now)?;
    deadline.checked_duration_since(Instant::now()).ok_or(3u8)?;
    Ok(outcome)
}
fn publish(dest: &Path, text: &str) -> io::Result<()> {
    let staging = dest.with_file_name(format!(".revgate-{}.tmp", std::process::id()));
    if staging == dest {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut file = File::create_new(&staging)?;
    let result = (|| {
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::hard_link(&staging, dest)
    })();
    let _ = fs::remove_file(staging);
    result
}
pub fn pipeline(args: PipelineArgs) -> (String, u8) {
    let dest = args.capture.clone();
    let deadline = Instant::now() + Duration::from_millis(args.timeout_ms.min(300_000));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(collect(args, deadline));
    });
    let (status, code) = match rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap_or(Err(3))
    {
        Ok(Outcome::Verdict(code, body)) => return (body.to_string(), code),
        Ok(Outcome::Snapshot(data)) => match dest {
            Some(path) if publish(&path, &data).is_ok() => ("captured", 0),
            _ => ("write_failed", 5),
        },
        Err(code) => ("inconclusive", code),
    };
    (
        json!({"v":2,"status":status,"source":"pipeline"}).to_string(),
        code,
    )
}

#[cfg(feature = "policy")]
pub fn policy(evaluate: bool, yaml: bool) -> (serde_json::Value, u8) {
    use std::io::BufRead;
    let mut input = io::stdin().lock();
    if !evaluate {
        let text = read(input, 65536).unwrap_or_default();
        return crate::policy::run(&text, yaml, None, 0);
    }
    let mut policy = String::new();
    for line in input.by_ref().take(65_543).lines() {
        let Ok(line) = line else {
            return (json!({"status":"invalid_policy"}), 2);
        };
        if yaml && line == "---" {
            break;
        }
        policy.push_str(&line);
        if !yaml {
            break;
        }
        policy.push('\n');
    }
    let validation = crate::policy::run(&policy, yaml, None, 0);
    if validation.1 != 0 {
        return validation;
    }
    let sample = read(input, 524288).unwrap_or_default();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |v| v.as_secs());
    crate::policy::run(&policy, yaml, Some(&sample), now)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod pipeline_tests {
    use super::*;
    #[test]
    fn mounted_collection_stops_inside_the_worker() {
        let dir = std::env::temp_dir().join(format!("rg-worker-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let plan = dir.join("plan");
        fs::write(&plan,r#"{"v":2,"run":"a","start":20,"end":30,"max_age_s":10,"route":"GET /","profile":"one","baseline":"b","candidate":"c","floor":1,"max_delta_pp":"0","streams":[{"source":"b","revision":"b","expected":1},{"source":"c","revision":"c","expected":1}]}"#).unwrap();
        for name in ["b.ndjson", "c.ndjson"] {
            fs::write(dir.join(name), "").unwrap();
        }
        let args = PipelineArgs {
            plan,
            input: None,
            log_dir: Some(dir.clone()),
            poll_ms: 60000,
            timeout_ms: 40,
            capture: None,
            baseline_file: None,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = collect(args, Instant::now() + Duration::from_millis(40));
            let _ = tx.send(result.err());
        });
        let result = rx.recv_timeout(Duration::from_secs(2));
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(result, Ok(Some(3)));
        worker.join().unwrap();
    }

    #[test]
    fn bounded_reader_never_accepts_a_prefix() {
        assert_eq!(read("abc".as_bytes(), 3).unwrap(), "abc");
        assert_eq!(read("abcd".as_bytes(), 3), Err(3));
        assert_eq!(read("".as_bytes(), 3).unwrap(), "");
    }

    #[test]
    fn mounted_files_must_stabilize_without_rewrites() {
        let dir = std::env::temp_dir().join(format!("rg-watch-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("log");
        let row = "{\"source\":\"one\"}\n";
        fs::write(&path, row).unwrap();
        let mut log = Log {
            source: "one",
            original: fs::metadata(&path).unwrap(),
            path: path.clone(),
            previous: String::new(),
            lines: 2,
        };
        let mut budget = 4096;
        assert_eq!(log.update(&mut budget), Ok(false));
        assert_eq!(budget, 4096 - row.len());
        assert_eq!(log.update(&mut budget), Ok(false));
        fs::write(&path, format!("{row}{}", row.trim())).unwrap();
        assert_eq!(log.update(&mut budget), Ok(false));
        assert_eq!(log.update(&mut budget), Ok(false));
        fs::write(&path, row.repeat(2)).unwrap();
        assert_eq!(log.update(&mut budget), Ok(false));
        assert_eq!(log.update(&mut budget), Ok(true));
        log.source = "wrong";
        assert_eq!(log.update(&mut budget), Err(3));
        log.source = "one";
        fs::write(&path, row).unwrap();
        assert_eq!(log.update(&mut budget), Err(3));
        fs::write(&path, row.repeat(3)).unwrap();
        assert_eq!(log.update(&mut budget), Ok(false));
        assert_eq!(log.update(&mut budget), Err(3));
        fs::rename(&path, dir.join("previous")).unwrap();
        fs::write(&path, row.repeat(3)).unwrap();
        log.lines = 3;
        assert_eq!(log.update(&mut budget), Err(3));
        assert!(file(&dir, 128).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn interrupted_staging_cannot_publish() {
        let dir = std::env::temp_dir().join(format!("rg-publish-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let temp = dir.join(format!(".revgate-{}.tmp", std::process::id()));
        assert!(publish(&temp, "partial").is_err());
        assert!(!temp.exists());
        fs::write(&temp, "partial").unwrap();
        let dest = dir.join("snapshot");
        assert!(publish(&dest, "complete").is_err());
        assert!(!dest.exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
