#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use revgate::report::{COMPARE_SCHEMA, Status};
use serde_json::{Value, json};

const BASELINE: &str = "64b8d95f77";
const CANDIDATE: &str = "75bc9649b6";

struct Recorded {
    request_line: String,
    body: String,
    arrived: Instant,
}

struct FakeImbh {
    url: String,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl FakeImbh {
    fn start(respond: impl Fn(usize) -> (u16, String) + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let request = read_request(&mut stream);
                let index = {
                    let mut all = recorded.lock().unwrap();
                    all.push(request);
                    all.len() - 1
                };
                let (status, body) = respond(index);
                let head = format!(
                    "HTTP/1.1 {status} Fake\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
            }
        });
        Self { url, requests }
    }

    fn serving(rows: Vec<Value>) -> Self {
        let body = Value::Array(rows).to_string();
        Self::start(move |_| (200, body.clone()))
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn first_request_at(&self) -> Instant {
        self.requests.lock().unwrap()[0].arrived
    }
}

fn read_request(stream: &mut TcpStream) -> Recorded {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).unwrap();
    let arrived = Instant::now();
    let mut content_length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap();
            }
        }
    }
    let mut body = vec![0; content_length];
    reader.read_exact(&mut body).unwrap();
    Recorded {
        request_line: request_line.trim_end().to_owned(),
        body: String::from_utf8(body).unwrap(),
        arrived,
    }
}

fn trace_id(revision: &str, index: usize) -> String {
    let prefix = if revision == BASELINE { 0xb } else { 0xc };
    format!("{prefix:x}{index:031x}")
}

fn row(revision: &str, index: usize, http_status: Value) -> Value {
    json!({
        "trace_id": trace_id(revision, index).to_uppercase(),
        "span_id": format!("{index:016X}"),
        "revision": revision,
        "http_status": http_status,
    })
}

fn rows(revision: &str, count: usize, failing: impl Fn(usize) -> bool) -> Vec<Value> {
    (0..count)
        .rev()
        .map(|i| row(revision, i, json!(if failing(i) { 500.0 } else { 200.0 })))
        .collect()
}

fn base_args(url: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = [
        "compare",
        "--namespace",
        "demo",
        "--deployment",
        "checkout",
        "--run-id",
        "smoke-42",
        "--route",
        "GET /checkout",
        "--baseline",
        BASELINE,
        "--candidate",
        CANDIDATE,
        "--expected-per-revision",
        "100",
        "--max-delta-pp",
        "5",
        "--timeout",
        "10s",
        "--poll-interval",
        "50ms",
        "--output",
        "json",
    ]
    .map(String::from)
    .to_vec();
    if let Some(url) = url {
        args.extend(["--imbh-url".to_owned(), url.to_owned()]);
    }
    args
}

fn with(mut args: Vec<String>, flag: &str, value: &str) -> Vec<String> {
    let at = args.iter().position(|a| a == flag).unwrap();
    args[at + 1] = value.to_owned();
    args
}

fn run(args: &[String]) -> Output {
    run_with_env(args, None)
}

fn run_with_env(args: &[String], imbh_url_env: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_revgate"));
    command.args(args).env_remove("REVGATE_IMBH_URL");
    if let Some(url) = imbh_url_env {
        command.env("REVGATE_IMBH_URL", url);
    }
    command.output().unwrap()
}

fn json_stdout(output: &Output) -> Value {
    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    assert_eq!(stdout.trim_end().lines().count(), 1, "stdout: {stdout}");
    let value: Value = serde_json::from_str(&stdout).unwrap();
    assert_conforms_to_schema(&value);
    value
}

fn schema() -> Value {
    serde_json::from_str(COMPARE_SCHEMA).unwrap()
}

fn assert_conforms_to_schema(output: &Value) {
    let validator = jsonschema::validator_for(&schema()).unwrap();
    let errors: Vec<String> = validator
        .iter_errors(output)
        .map(|e| format!("{} at {}", e, e.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{output} breaks the schema: {errors:?}");
}

fn tally(revision: &str, observed: u64, http_5xx: u64) -> Value {
    json!({ "revision": revision, "observed": observed, "http_5xx": http_5xx })
}

#[test]
fn no_failures_on_either_side_passes_with_exit_0() {
    let mut spans = rows(BASELINE, 100, |_| false);
    spans.extend(rows(CANDIDATE, 100, |_| false));
    let imbh = FakeImbh::serving(spans);

    let output = run_with_env(&base_args(None), Some(&imbh.url));

    assert_eq!(output.status.code(), Some(0));
    let report = json_stdout(&output);
    assert_eq!(report["status"], "pass");
    assert_eq!(report["expected_per_revision"], 100);
    assert_eq!(report["baseline"], tally(BASELINE, 100, 0));
    assert_eq!(report["candidate"], tally(CANDIDATE, 100, 0));
    assert_eq!(report["delta_pp"].as_f64(), Some(0.0));
    assert_eq!(report["max_delta_pp"].as_f64(), Some(5.0));
    assert_eq!(report["evidence"], json!([]));
}

#[test]
fn candidate_failures_within_the_allowance_pass_and_still_give_evidence() {
    let mut spans = rows(BASELINE, 100, |_| false);
    spans.extend(rows(CANDIDATE, 100, |i| i == 42));
    let imbh = FakeImbh::serving(spans);

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(0));
    let report = json_stdout(&output);
    assert_eq!(report["status"], "pass");
    assert_eq!(report["delta_pp"].as_f64(), Some(1.0));
    assert_eq!(
        report["evidence"],
        json!([{ "trace_id": trace_id(CANDIDATE, 42), "http_status": 500 }])
    );
}

#[test]
fn ten_new_candidate_failures_are_a_regression_with_exit_1() {
    let failing = |i: usize| i % 10 == 7;
    let mut spans = rows(BASELINE, 100, |_| false);
    spans.extend(rows(CANDIDATE, 100, failing));
    let imbh = FakeImbh::serving(spans);

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(1));
    let report = json_stdout(&output);
    assert_eq!(report["status"], "regression");
    assert_eq!(report["baseline"], tally(BASELINE, 100, 0));
    assert_eq!(report["candidate"], tally(CANDIDATE, 100, 10));
    assert_eq!(report["delta_pp"].as_f64(), Some(10.0));
    let expected_evidence: Vec<Value> = [7, 17, 27]
        .map(|i| json!({ "trace_id": trace_id(CANDIDATE, i), "http_status": 500 }))
        .to_vec();
    assert_eq!(report["evidence"], Value::Array(expected_evidence));
}

#[test]
fn a_short_candidate_is_inconclusive_with_exit_3_within_the_timeout() {
    let mut spans = rows(BASELINE, 100, |_| false);
    spans.extend(rows(CANDIDATE, 80, |_| false));
    let imbh = FakeImbh::serving(spans);
    let args = with(base_args(Some(&imbh.url)), "--timeout", "1s");

    let started = Instant::now();
    let output = run(&args);
    let elapsed = started.elapsed();

    assert_eq!(output.status.code(), Some(3));
    assert!(elapsed < Duration::from_millis(1800), "took {elapsed:?}");
    assert!(imbh.request_count() > 1, "the command did not poll");
    let report = json_stdout(&output);
    assert_eq!(report["status"], "inconclusive");
    assert_eq!(report["reason"], "insufficient_spans");
    assert_eq!(report["expected_per_revision"], 100);
    assert_eq!(report["baseline"], tally(BASELINE, 100, 0));
    assert_eq!(report["candidate"], tally(CANDIDATE, 80, 0));
}

#[test]
fn a_query_cut_off_by_the_timeout_judges_the_last_result() {
    let body = {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 80, |_| false));
        Value::Array(spans).to_string()
    };
    let imbh = FakeImbh::start(move |index| {
        if index > 0 {
            thread::sleep(Duration::from_secs(3));
        }
        (200, body.clone())
    });
    let args = with(base_args(Some(&imbh.url)), "--timeout", "1s");

    let started = Instant::now();
    let output = run(&args);
    let elapsed = started.elapsed();

    assert_eq!(output.status.code(), Some(3));
    assert!(elapsed < Duration::from_millis(1800), "took {elapsed:?}");
    assert_eq!(json_stdout(&output)["candidate"], tally(CANDIDATE, 80, 0));
}

#[test]
fn a_cut_off_query_still_ends_within_the_timeout() {
    let body = {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 80, |_| false));
        Value::Array(spans).to_string()
    };
    let imbh = FakeImbh::start(move |index| {
        if index > 0 {
            thread::sleep(Duration::from_secs(6));
        }
        (200, body.clone())
    });
    let args = with(base_args(Some(&imbh.url)), "--timeout", "3s");

    let output = run(&args);
    let since_first_query = imbh.first_request_at().elapsed();

    assert_eq!(output.status.code(), Some(3));
    assert!(
        since_first_query < Duration::from_secs(3),
        "the command ended {since_first_query:?} after its first query with --timeout 3s"
    );
}

#[test]
fn spans_arriving_late_are_picked_up_by_polling() {
    let early = {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 50, |_| false));
        Value::Array(spans).to_string()
    };
    let complete = {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 100, |_| false));
        Value::Array(spans).to_string()
    };
    let imbh = FakeImbh::start(move |index| {
        (
            200,
            if index < 2 {
                early.clone()
            } else {
                complete.clone()
            },
        )
    });

    let started = Instant::now();
    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(0));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(imbh.request_count(), 3);
    assert_eq!(json_stdout(&output)["candidate"], tally(CANDIDATE, 100, 0));
}

#[test]
fn resent_spans_count_once_per_revision() {
    let failing = |i: usize| i < 10;
    let mut spans = Vec::new();
    for i in 0..100 {
        let baseline = row(BASELINE, i, json!(200.0));
        let candidate = row(CANDIDATE, i, json!(if failing(i) { 500.0 } else { 200.0 }));
        let mut resent = candidate.clone();
        resent["trace_id"] = json!(trace_id(CANDIDATE, i));
        spans.extend([baseline.clone(), candidate, baseline, resent]);
    }
    let imbh = FakeImbh::serving(spans);

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(1));
    let report = json_stdout(&output);
    assert_eq!(report["baseline"], tally(BASELINE, 100, 0));
    assert_eq!(report["candidate"], tally(CANDIDATE, 100, 10));
    assert_eq!(report["delta_pp"].as_f64(), Some(10.0));
}

#[test]
fn rows_that_share_a_span_id_and_differ_are_a_query_failure_with_exit_4() {
    let other_revision = {
        let mut row = row(BASELINE, 7, json!(200.0));
        row["trace_id"] = json!(trace_id(CANDIDATE, 7));
        row
    };
    for conflict in [row(CANDIDATE, 7, json!(500.0)), other_revision] {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 100, |_| false));
        spans.push(conflict);
        let imbh = FakeImbh::serving(spans);

        let output = run(&base_args(Some(&imbh.url)));

        assert_eq!(output.status.code(), Some(4));
        let report = json_stdout(&output);
        assert_eq!(report["status"], "query_failed");
        let error = report["error"].as_str().unwrap();
        assert!(error.contains(&trace_id(CANDIDATE, 7)), "{error}");
        assert!(error.contains(&format!("{:016x}", 7)), "{error}");
    }
}

#[test]
fn a_status_that_imbh_reads_as_a_whole_number_counts() {
    let mut spans = rows(BASELINE, 100, |_| false);
    spans.extend((0..100).map(|i| row(CANDIDATE, i, json!(if i < 6 { 503.0 } else { 204.0 }))));
    let imbh = FakeImbh::serving(spans);

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(1));
    let report = json_stdout(&output);
    assert_eq!(report["candidate"], tally(CANDIDATE, 100, 6));
    assert_eq!(report["evidence"][0]["http_status"], json!(503));
}

#[test]
fn a_status_that_imbh_cannot_read_as_a_number_is_a_query_failure_with_exit_4() {
    for status in [json!(null), json!(500.5)] {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 99, |_| false));
        spans.push(row(CANDIDATE, 99, status.clone()));
        let imbh = FakeImbh::serving(spans);

        let output = run(&base_args(Some(&imbh.url)));

        assert_eq!(output.status.code(), Some(4), "status {status}");
        let report = json_stdout(&output);
        assert_eq!(report["status"], "query_failed");
        let error = report["error"].as_str().unwrap();
        assert!(error.contains("http.response.status_code"), "{error}");
    }
}

#[test]
fn an_imbh_error_status_is_a_query_failure_with_exit_4() {
    let imbh = FakeImbh::start(|_| (500, r#"{"error":"boom"}"#.to_owned()));

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(4));
    let report = json_stdout(&output);
    assert_eq!(report["status"], "query_failed");
    assert!(report["error"].as_str().unwrap().contains("500"));
}

#[test]
fn an_unparseable_response_is_a_query_failure_with_exit_4() {
    let imbh = FakeImbh::start(|_| (200, r#"{"rows":[]}"#.to_owned()));

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(4));
    assert_eq!(json_stdout(&output)["status"], "query_failed");
}

#[test]
fn an_unreachable_imbh_is_a_query_failure_with_exit_4() {
    let url = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };

    let output = run(&base_args(Some(&url)));

    assert_eq!(output.status.code(), Some(4));
    assert_eq!(json_stdout(&output)["status"], "query_failed");
}

#[test]
fn argument_errors_exit_2_with_empty_stdout() {
    let without_candidate: Vec<String> = {
        let args = base_args(Some("http://127.0.0.1:9"));
        let at = args.iter().position(|a| a == "--candidate").unwrap();
        args.into_iter()
            .enumerate()
            .filter(|(i, _)| *i != at && *i != at + 1)
            .map(|(_, a)| a)
            .collect()
    };
    let cases = [
        without_candidate,
        with(
            base_args(Some("http://127.0.0.1:9")),
            "--run-id",
            "smoke-42' OR '1'='1",
        ),
        with(
            base_args(Some("http://127.0.0.1:9")),
            "--candidate",
            BASELINE,
        ),
        with(
            base_args(Some("http://127.0.0.1:9")),
            "--expected-per-revision",
            "0",
        ),
        with(base_args(Some("http://127.0.0.1:9")), "--timeout", "soon"),
        with(
            base_args(Some("http://127.0.0.1:9")),
            "--timeout",
            "18446744073709551615s",
        ),
        with(base_args(Some("http://127.0.0.1:9")), "--timeout", "0s"),
        with(base_args(Some("http://127.0.0.1:9")), "--timeout", "86401s"),
        with(
            base_args(Some("http://127.0.0.1:9")),
            "--max-delta-pp",
            "-1",
        ),
        with(
            base_args(Some("http://127.0.0.1:9")),
            "--max-delta-pp",
            "NaN",
        ),
        with(
            base_args(Some("http://127.0.0.1:9")),
            "--max-delta-pp",
            "1e2",
        ),
        with(
            base_args(Some("http://127.0.0.1:9")),
            "--max-delta-pp",
            "-0",
        ),
        with(
            base_args(Some("http://127.0.0.1:9")),
            "--max-delta-pp",
            ".5",
        ),
        base_args(Some("http://")),
        base_args(Some("https://127.0.0.1:9")),
    ];
    for args in cases {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(2), "args: {args:?}");
        assert!(output.stdout.is_empty(), "args: {args:?}");
    }
}

#[test]
fn imbh_receives_a_post_to_api_query_naming_the_route_and_run() {
    let mut spans = rows(BASELINE, 100, |_| false);
    spans.extend(rows(CANDIDATE, 100, |_| false));
    let imbh = FakeImbh::serving(spans);
    let args = with(base_args(Some(&imbh.url)), "--route", "GET /it's");

    let output = run(&args);

    assert_eq!(output.status.code(), Some(0));
    let requests = imbh.requests.lock().unwrap();
    let request = requests.first().unwrap();
    assert!(
        request.request_line.starts_with("POST /api/query "),
        "{}",
        request.request_line
    );
    let body: Value = serde_json::from_str(&request.body).unwrap();
    let sql = body["query"].as_str().unwrap();
    assert!(sql.contains("'GET /it''s'"), "{sql}");
    assert!(sql.contains("'smoke-42'"), "{sql}");
    assert!(sql.contains(&format!("'{BASELINE}'")), "{sql}");
    assert!(sql.contains(&format!("'{CANDIDATE}'")), "{sql}");
    let columns = sql
        .strip_prefix("SELECT ")
        .and_then(|rest| rest.split_once(" FROM spans "))
        .map(|(columns, _)| columns);
    assert_eq!(
        columns,
        Some(
            "hex(trace_id) AS trace_id, hex(span_id) AS span_id, \
             json_get_str(resource, 'k8s.pod.label.pod-template-hash') AS revision, \
             json_get_num(attributes, 'http.response.status_code') AS http_status"
        ),
        "{sql}"
    );
}

#[test]
fn schema_compare_prints_the_schema_with_every_status() {
    let output = run(&["schema".to_owned(), "compare".to_owned()]);

    assert_eq!(output.status.code(), Some(0));
    let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(printed, schema());
    assert_eq!(
        printed["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    let in_schema: BTreeSet<String> = printed["properties"]["status"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    let in_rust: BTreeSet<String> = Status::ALL
        .iter()
        .map(|s| {
            serde_json::to_value(s)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(in_schema, in_rust);
}

#[test]
fn the_schema_is_a_valid_draft_2020_12_schema() {
    jsonschema::meta::validate(&schema()).unwrap();
}

#[test]
fn the_schema_check_rejects_an_output_that_breaks_the_contract() {
    let pass = json!({
        "schema_version": 1,
        "status": "pass",
        "expected_per_revision": 100,
        "baseline": tally(BASELINE, 100, 0),
        "candidate": tally(CANDIDATE, 100, 1),
        "delta_pp": 1.0,
        "max_delta_pp": 5.0,
        "evidence": [{ "trace_id": trace_id(CANDIDATE, 1), "http_status": 500 }],
    });
    let validator = jsonschema::validator_for(&schema()).unwrap();
    assert!(validator.is_valid(&pass));
    let broken: [(&str, Value); 6] = [
        (
            "/evidence/0/trace_id",
            json!(trace_id(CANDIDATE, 1).to_uppercase()),
        ),
        ("/evidence/0/http_status", json!(200)),
        ("/delta_pp", json!(null)),
        ("/status", json!("inconclusive")),
        ("/schema_version", json!(2)),
        ("/baseline/observed", json!(-1)),
    ];
    for (pointer, value) in broken {
        let mut output = pass.clone();
        *output.pointer_mut(pointer).unwrap() = value;
        assert!(!validator.is_valid(&output), "{pointer} accepted: {output}");
    }
    let mut extra = pass.clone();
    extra["reason"] = json!("insufficient_spans");
    assert!(!validator.is_valid(&extra), "{extra}");
}

#[test]
fn a_response_of_several_megabytes_is_read_in_full() {
    let mut spans = rows(BASELINE, 20_000, |_| false);
    spans.extend(rows(CANDIDATE, 20_000, |_| false));
    let body = Value::Array(spans).to_string();
    assert!(body.len() > 2_000_000, "{} bytes", body.len());
    let imbh = FakeImbh::start(move |_| (200, body.clone()));

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        json_stdout(&output)["candidate"],
        tally(CANDIDATE, 20_000, 0)
    );
}

#[test]
fn a_later_query_that_fails_is_a_query_failure_with_exit_4() {
    let short = {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 50, |_| false));
        Value::Array(spans).to_string()
    };
    let imbh = FakeImbh::start(move |index| {
        if index == 0 {
            (200, short.clone())
        } else {
            (400, r#"{"error":"table spans is gone"}"#.to_owned())
        }
    });

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(4));
    let report = json_stdout(&output);
    assert_eq!(report["status"], "query_failed");
    assert!(
        report["error"].as_str().unwrap().contains("400"),
        "{report}"
    );
    assert_eq!(imbh.request_count(), 2);
}

#[test]
fn stderr_reports_each_query_once_in_order() {
    let mut spans = rows(BASELINE, 100, |_| false);
    spans.extend(rows(CANDIDATE, 80, |_| false));
    let imbh = FakeImbh::serving(spans);
    let args = with(base_args(Some(&imbh.url)), "--timeout", "1s");

    let output = run(&args);

    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8(output.stderr).unwrap();
    let numbers: Vec<usize> = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("revgate: query "))
        .map(|rest| rest.split(':').next().unwrap().parse().unwrap())
        .collect();
    assert!(numbers.len() > 1, "the command did not poll: {stderr}");
    assert_eq!(numbers, (1..=numbers.len()).collect::<Vec<_>>(), "{stderr}");
    assert!(
        stderr.contains(&format!("candidate {CANDIDATE} observed 80/100")),
        "{stderr}"
    );
}

#[test]
fn polling_does_not_sleep_past_the_timeout() {
    let mut spans = rows(BASELINE, 100, |_| false);
    spans.extend(rows(CANDIDATE, 80, |_| false));
    let imbh = FakeImbh::serving(spans);
    let args = with(
        with(base_args(Some(&imbh.url)), "--timeout", "4s"),
        "--poll-interval",
        "3s",
    );

    let started = Instant::now();
    let output = run(&args);
    let elapsed = started.elapsed();

    assert_eq!(output.status.code(), Some(3));
    assert_eq!(imbh.request_count(), 2);
    assert!(
        elapsed < Duration::from_secs(4),
        "--timeout 4s with --poll-interval 3s took {elapsed:?}"
    );
}
