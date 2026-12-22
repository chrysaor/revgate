#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

struct Case {
    dir: PathBuf,
    plan: Value,
}
impl Case {
    fn new() -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "rg-input-{}-{}-{:?}",
            std::process::id(),
            stamp.as_nanos(),
            std::thread::current().id()
        ));
        fs::create_dir(&dir).unwrap();
        let end = stamp.as_secs() - 2;
        let plan = json!({"v":2,"run":"canary-9","route":"GET /cart","profile":"test-eu","start":end-60,"end":end,"max_age_s":3600,"baseline":"blue","candidate":"green","floor":2,"max_delta_pp":"1","streams":[{"source":"s1","revision":"blue","expected":2},{"source":"s2","revision":"green","expected":2}]});
        Self { dir, plan }
    }
    fn rows(&self, i: usize, status: u16) -> String {
        let p = &self.plan;
        let s = &p["streams"][i];
        (1..=3).map(|seq|{
            let mut row=json!({"v":2,"run":p["run"],"profile":p["profile"],"route":p["route"],"source":s["source"],"revision":s["revision"],"seq":seq});
            if seq==3 {row["end"]=json!(true);} else {row["at"]=p["start"].clone();row["status"]=json!(status);}
            format!("{row}\n")
        }).collect()
    }
    fn cmd(&self) -> Command {
        fs::write(self.dir.join("plan"), self.plan.to_string()).unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_revgate"));
        c.current_dir(&self.dir)
            .args(["pipeline", "--plan", "plan", "--timeout-ms", "1500"]);
        c
    }
    fn run(&self, args: &[&str], input: &str, code: i32) -> Value {
        let started = std::time::Instant::now();
        let mut child = self
            .cmd()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "args={args:?} elapsed={:?} {out:?}",
            started.elapsed()
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
}
impl Drop for Case {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn pipeline_same_decision_for_stdin_file_and_logs() {
    let mut case = Case::new();
    for (status, floor, code, want) in [
        (200, 2, 0, "pass"),
        (500, 2, 1, "regression"),
        (200, 3, 3, "inconclusive"),
    ] {
        case.plan["floor"] = json!(floor);
        let b = case.rows(0, 200);
        let c = case.rows(1, status);
        let all = format!("{b}{c}");
        fs::write(case.dir.join("data"), &all).unwrap();
        fs::write(case.dir.join("s1.ndjson"), &b).unwrap();
        fs::write(case.dir.join("s2.ndjson"), &c).unwrap();
        let result = case.run(&[], &all, code);
        assert_eq!(result["status"], want);
        assert_eq!(result["run"], "canary-9");
        assert_eq!(result["window"]["end"], case.plan["end"]);
        assert_eq!(case.run(&["--input", "data"], "", code), result);
        assert_eq!(
            case.run(&["--log-dir", ".", "--poll-ms", "20"], "", code),
            result
        );
    }
}

#[test]
fn pipeline_immutable_snapshot_replay_rechecks_provenance() {
    let mut case = Case::new();
    for field in ["start", "end"] {
        case.plan[field] = json!(case.plan[field].as_u64().unwrap() - 60);
    }
    case.plan["run"] = json!("old");
    let b = case.rows(0, 200);
    let captured = case.run(&["--capture", "baseline"], &b, 0);
    assert_eq!(captured["status"], "captured");
    let file = case.dir.join("baseline");
    let original = fs::read(&file).unwrap();
    case.run(&["--capture", "baseline"], &case.rows(0, 500), 5);
    assert_eq!(fs::read(&file).unwrap(), original);
    case.plan["history"] = json!({"run":"old","start":case.plan["start"],"end":case.plan["end"]});
    for field in ["start", "end"] {
        case.plan[field] = json!(case.plan[field].as_u64().unwrap() + 60);
    }
    case.plan["run"] = json!("new");
    let args = ["--baseline-file", "baseline"];
    case.run(&args, &case.rows(1, 200), 0);
    case.run(&args, &case.rows(1, 500), 1);
    case.plan["max_age_s"] = json!(30);
    case.run(&args, &case.rows(1, 200), 3);
    case.plan["max_age_s"] = json!(3600);
    case.plan["profile"] = json!("wrong");
    case.run(&args, &case.rows(1, 200), 3);
    case.plan["profile"] = json!("test-eu");
    fs::write(file, &original[..original.len() - 1]).unwrap();
    case.run(&args, &case.rows(1, 200), 3);
}

#[test]
fn pipeline_stale_partial_and_conflicting_evidence_holds() {
    let mut case = Case::new();
    let b = case.rows(0, 200);
    let c = case.rows(1, 200);
    let data = format!("{b}{c}");
    for bad in [
        b.clone(),
        format!("{b}{b}{c}"),
        data.replace("canary-9", "wrong"),
        data.replace("s1", "s2"),
        data.replace("\"seq\":1", "\"seq\":2"),
        data.replace(
            &case.plan["start"].to_string(),
            &case.plan["end"].to_string(),
        ),
        data.trim_end().to_string(),
    ] {
        case.run(&[], &bad, 3);
    }
    case.plan["max_age_s"] = json!(1);
    case.run(&[], &data, 3);
}

#[test]
fn pipeline_plan_and_record_boundaries_are_enforced() {
    let mut c = Case::new();
    let data = format!("{}{}", c.rows(0, 200), c.rows(1, 200));
    let plan = c.plan.clone();
    for (k, v) in [
        ("v", json!(1)),
        ("start", plan["end"].clone()),
        ("candidate", json!("blue")),
        (
            "streams",
            json!([{"source":"s1","revision":"blue","expected":2},{"source":"s2","revision":"blue","expected":2}]),
        ),
        (
            "streams",
            json!([{"source":"s1","revision":"grey","expected":2},{"source":"s2","revision":"green","expected":2}]),
        ),
    ] {
        c.plan = plan.clone();
        c.plan[k] = v;
        c.run(&[], &data, 2);
    }
    fs::write(c.dir.join("archive"), "invalid header\n").unwrap();
    for (run, delta, span) in [("canary-9", 0, 60), ("old", 1, 60), ("old", 0, 59)] {
        c.plan = plan.clone();
        let end = plan["start"].as_u64().unwrap() + delta;
        c.plan["history"] = json!({"run":run,"start":end-span,"end":end});
        c.run(&["--baseline-file", "archive"], "", 2);
    }
    let end = plan["start"].as_u64().unwrap();
    c.plan["history"] = json!({"run":"old","start":end-60,"end":end});
    c.run(&["--baseline-file", "archive"], "", 3);
    c.run(&[], "", 2);
    c.plan = plan;
    let extra = " ".repeat(4097);
    for bad in [
        format!("{extra}{data}"),
        data.replacen("\"status\":200", "\"status\":199", 1),
        data.replacen(
            "\"status\":200",
            "\"status\":200,\"duration_ns\":9223372036854775808",
            1,
        ),
        data.replacen("\"end\":true", "\"end\":true,\"duration_ns\":1", 1),
        data.replacen("\"end\":true", "\"end\":true,\"status\":null", 1),
        data.replacen("test-eu", "wrong", 1),
        data.replacen("GET /cart", "GET /other", 1),
        data.replacen("blue", "green", 1),
        data.replacen("\"v\":2", "\"v\":1", 1),
        data.lines()
            .filter(|s| !s.contains("s2") || !s.contains("end"))
            .map(|s| format!("{s}\n"))
            .collect(),
    ] {
        c.run(&[], &bad, 3);
    }
    c.run(&["--capture", "snapshot"], &data, 3);
    c.plan["floor"] = json!(3);
    c.run(&["--capture", "snapshot"], &c.rows(0, 200), 3);
    assert!(!c.dir.join("snapshot").exists());
}
#[test]
fn pipeline_checks_respect_modes_and_sample_floors() {
    let mut c = Case::new();
    let data = format!("{}{}", c.rows(0, 200), c.rows(1, 200));
    let timed = data.replace("\"status\":200", "\"status\":200,\"duration_ns\":1000");
    for key in ["p95", "p99"] {
        c.plan[key] = json!({"mode":"required","max_increase_pct":"10"});
        c.run(&[], &data, 3);
        let result = c.run(&[], &timed, 3);
        assert_eq!(result["percentiles"][0]["reason"], "insufficient_samples");
        c.plan[key]["mode"] = json!("report");
        c.run(&[], &timed, 0);
        c.plan.as_object_mut().unwrap().remove(key);
    }
}
#[test]
fn pipeline_mounted_capture_and_replay_only_read_the_selected_sources() {
    let mut c = Case::new();
    for field in ["start", "end"] {
        c.plan[field] = json!(c.plan[field].as_u64().unwrap() - 60);
    }
    fs::write(c.dir.join("s1.ndjson"), c.rows(0, 200)).unwrap();
    c.run(
        &["--log-dir", ".", "--poll-ms", "10", "--capture", "old"],
        "",
        0,
    );
    let snapshot = fs::read_to_string(c.dir.join("old")).unwrap();
    assert!(snapshot.contains("\"unit\":\"ns\""));
    fs::remove_file(c.dir.join("s1.ndjson")).unwrap();
    c.plan["history"] = json!({"run":"canary-9","start":c.plan["start"],"end":c.plan["end"]});
    for field in ["start", "end"] {
        c.plan[field] = json!(c.plan[field].as_u64().unwrap() + 60);
    }
    c.plan["run"] = json!("new");
    fs::write(c.dir.join("s2.ndjson"), c.rows(1, 200)).unwrap();
    c.run(
        &[
            "--log-dir",
            ".",
            "--poll-ms",
            "10",
            "--baseline-file",
            "old",
        ],
        "",
        0,
    );
    fs::write(
        c.dir.join("old"),
        snapshot.replace("\"unit\":\"ns\"", "\"unit\":\"ms\""),
    )
    .unwrap();
    c.run(&["--baseline-file", "old"], &c.rows(1, 200), 3);
}
#[test]
fn pipeline_schema_describes_producer_examples() {
    let output = Command::new(env!("CARGO_BIN_EXE_revgate"))
        .args(["schema", "pipeline"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let schema: Value = serde_json::from_slice(&output.stdout).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let examples = schema["examples"].as_array().unwrap();
    assert_eq!(examples.len(), 3);
    for v in examples {
        assert!(validator.is_valid(v));
    }
    let c = Case::new();
    assert!(validator.is_valid(&c.plan));
    for line in c.rows(0, 200).lines() {
        assert!(validator.is_valid(&serde_json::from_str(line).unwrap()));
    }
    let mut bad = examples[2].clone();
    bad["at"] = json!(123);
    assert!(!validator.is_valid(&bad));
}

#[test]
fn pipeline_floor_holds_even_when_latency_regresses() {
    let mut c = Case::new();
    c.plan["p99"] = json!({"mode":"required","max_increase_pct":"10"});
    let mut data = String::new();
    for i in 0..2 {
        c.plan["streams"][i]["expected"] = json!(368);
        let rows = c.rows(i, 200);
        let mut row: Value = serde_json::from_str(rows.lines().next().unwrap()).unwrap();
        row["duration_ns"] = json!(1000 + i * 500);
        for seq in 1..=368 {
            row["seq"] = json!(seq);
            data.push_str(&format!("{row}\n"));
        }
        let mut end: Value = serde_json::from_str(rows.lines().last().unwrap()).unwrap();
        end["seq"] = json!(369);
        data.push_str(&format!("{end}\n"));
    }
    fs::write(c.dir.join("events"), data).unwrap();
    for (floor, mode, code) in [
        (368, "required", 1),
        (369, "required", 3),
        (368, "report", 0),
    ] {
        c.plan["floor"] = json!(floor);
        c.plan["p99"]["mode"] = json!(mode);
        let report = c.run(&["--input", "events"], "", code);
        assert_eq!(report["percentiles"][0]["status"], "regression");
        assert_eq!(report["percentiles"][0]["candidate_count"], 368);
    }
}

#[test]
fn pipeline_stalled_stdin_exits_without_a_snapshot() {
    let c = Case::new();
    let mut child = c
        .cmd()
        .args(["--capture", "old"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let _writer = child.stdin.take().unwrap();
    let result = bounded_wait(&mut child);
    assert_eq!(result.code(), Some(3));
    assert!(!c.dir.join("old").exists());
}

#[test]
fn pipeline_one_poll_cannot_confirm_stability() {
    let c = Case::new();
    fs::write(c.dir.join("s1.ndjson"), c.rows(0, 200)).unwrap();
    fs::write(c.dir.join("s2.ndjson"), c.rows(1, 200)).unwrap();
    c.run(&["--log-dir", ".", "--poll-ms", "3000"], "", 3);
}

fn bounded_wait(child: &mut std::process::Child) -> std::process::ExitStatus {
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if started.elapsed() > std::time::Duration::from_secs(6) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("pipeline did not terminate");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(unix)]
#[test]
fn pipeline_reuses_stdin_after_a_timeout() {
    use revgate::{cli::PipelineArgs, input::pipeline};
    if std::env::var_os("REVGATE_TEST_REUSE_STDIN").is_some() {
        let run = |timeout_ms| {
            pipeline(PipelineArgs {
                plan: "plan".into(),
                input: None,
                log_dir: None,
                timeout_ms,
                poll_ms: 10,
                capture: None,
                baseline_file: None,
            })
            .1
        };
        assert_eq!(run(60), 3);
        fs::write("ready", "").unwrap();
        assert_eq!(run(2000), 0);
        return;
    }
    let c = Case::new();
    fs::write(c.dir.join("plan"), c.plan.to_string()).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .current_dir(&c.dir)
        .args([
            "--exact",
            "pipeline_reuses_stdin_after_a_timeout",
            "--nocapture",
        ])
        .env("REVGATE_TEST_REUSE_STDIN", "1")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    while !c.dir.join("ready").exists() && started.elapsed() < std::time::Duration::from_secs(4) {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let ready = c.dir.join("ready").exists();
    let data = format!("{}{}", c.rows(0, 200), c.rows(1, 200));
    let write = child.stdin.take().unwrap().write_all(data.as_bytes());
    let status = bounded_wait(&mut child);
    assert!(ready && write.is_ok() && status.success());
}
