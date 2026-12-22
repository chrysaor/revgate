#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use std::process::Output;
use std::time::{SystemTime, UNIX_EPOCH};

use common::{FakeImbh, run_with_env};
use serde_json::{Value, json};

const BASELINE: &str = "64b8d95f77";
const CANDIDATE: &str = "75bc9649b6";
const TRACE: &str = "000a8df0ec13a159f8c7947fb64ccd8c";

fn span(revision: &str, index: usize, status: u16) -> Value {
    json!({
        "spanID": format!("{index:016x}"),
        "name": "GET /checkout",
        "startTimeUnixNano": "1796216232725657000",
        "durationNanos": "5000",
        "attributes": [
            {"key": "k8s.pod.label.pod-template-hash", "value": {"stringValue": revision}},
            {"key": "kind", "value": {"stringValue": "server"}},
            {"key": "http.response.status_code", "value": {"intValue": status.to_string()}},
        ],
    })
}

fn search_body(baseline_failures: usize, candidate_failures: usize) -> String {
    let mut traces = Vec::new();
    for (prefix, revision, failures) in [
        (0xb, BASELINE, baseline_failures),
        (0xc, CANDIDATE, candidate_failures),
    ] {
        for i in 0..100 {
            let set = json!({"spans": [span(revision, i, if i < failures { 500 } else { 200 })], "matched": 1});
            traces.push(json!({
                "traceID": format!("{prefix:x}{i:031x}"),
                "spanSet": set,
                "spanSets": [set],
            }));
        }
    }
    json!({"traces": traces, "metrics": {"completedJobs": 1, "totalJobs": 1}}).to_string()
}

fn tempo(search: String) -> FakeImbh {
    FakeImbh::routing(move |line| {
        if line.starts_with("GET /api/search?") {
            (200, search.clone())
        } else {
            (404, "trace not found".to_owned())
        }
    })
}

fn run(args: &[&str]) -> Output {
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    run_with_env(&args, &[])
}

fn compare(url: &str, extra: &[&str]) -> Output {
    let mut args = vec![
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
        "--timeout",
        "5s",
        "--output",
        "json",
        "--store",
        "tempo",
        "--tempo-url",
        url,
    ];
    args.extend_from_slice(extra);
    run(&args)
}

fn report(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}

fn now() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

fn field<'a>(fields: &'a [(String, String)], name: &str) -> &'a str {
    fields
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
        .unwrap()
}

#[test]
fn compare_judges_the_spans_of_a_tempo_search() {
    let store = tempo(search_body(0, 10));
    let output = compare(&store.url, &[]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report = report(&output);
    assert_eq!(report["status"], "regression");
    assert_eq!(report["baseline"]["observed"], 100);
    assert_eq!(report["candidate"]["http_5xx"], 10);
    assert_eq!(
        report["evidence"][0]["trace_id"],
        "c0000000000000000000000000000000"
    );
}

#[test]
fn a_search_asks_for_traceql_over_the_window_that_ends_now() {
    let store = tempo(search_body(0, 0));
    let before = now();
    let output = compare(&store.url, &["--tempo-window", "2h"]);
    let after = now();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let (path, fields) = store.get_requests().remove(0);
    assert_eq!(path, "/api/search");
    assert!(
        field(&fields, "q").contains("span.\"revgate.run_id\" = \"smoke-42\""),
        "{fields:?}"
    );
    assert_eq!(field(&fields, "limit"), "100000");
    assert_eq!(field(&fields, "spss"), "100");
    let start: i64 = field(&fields, "start").parse().unwrap();
    let end: i64 = field(&fields, "end").parse().unwrap();
    assert!(before < end && end <= after + 1, "{end}");
    assert_eq!(end - start, 7201);
}

#[test]
fn the_default_window_is_one_hour() {
    let store = tempo(search_body(0, 0));
    let output = compare(&store.url, &[]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let (_, fields) = store.get_requests().remove(0);
    let start: i64 = field(&fields, "start").parse().unwrap();
    let end: i64 = field(&fields, "end").parse().unwrap();
    assert_eq!(end - start, 3601);
}

#[test]
fn an_error_answer_of_tempo_is_query_failed_with_exit_4() {
    let store = FakeImbh::start(|_| (400, "invalid TraceQL".to_owned()));
    let output = compare(&store.url, &[]);
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    assert_eq!(
        report(&output)["error"],
        format!(
            "Tempo answered 400 at {}/api/search: invalid TraceQL",
            store.url
        )
    );
}

#[test]
fn a_search_that_tempo_cannot_find_is_query_failed() {
    let store = FakeImbh::start(|_| (404, "404 page not found".to_owned()));
    let output = compare(&store.url, &[]);
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    assert_eq!(
        report(&output)["error"],
        format!("Tempo answered 404 at {}/api/search", store.url)
    );
}

#[test]
fn trace_reads_the_trace_endpoint_and_a_missing_trace_is_not_found() {
    let store = tempo(search_body(0, 0));
    let url = format!("{}/", store.url);
    let output = run(&[
        "trace",
        TRACE,
        "--store",
        "tempo",
        "--tempo-url",
        &url,
        "--output",
        "json",
    ]);
    assert_eq!(output.status.code(), Some(6), "{output:?}");
    assert_eq!(report(&output)["status"], "not_found");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("revgate: trace {TRACE}: no spans in Tempo")),
        "{stderr}"
    );
    assert_eq!(
        store.request_lines(),
        [format!("GET /api/v2/traces/{TRACE} HTTP/1.1")]
    );
}

#[test]
fn a_tempo_url_or_window_that_breaks_the_rule_is_an_argument_error_that_hides_the_url() {
    for (flag, value, message) in [
        (
            "--tempo-url",
            "http://u:secret@tempo:3200",
            "Tempo URL must start with",
        ),
        (
            "--tempo-url",
            "http://tempo:3200/?secret=1",
            "Tempo URL must start with",
        ),
        (
            "--tempo-url",
            "http://tempo:3200/#secret",
            "Tempo URL must start with",
        ),
        ("--tempo-url", "ftp://tempo", "Tempo URL must start with"),
        ("--tempo-url", "http://", "Tempo URL must start with"),
        ("--tempo-url", "http:///path", "Tempo URL must start with"),
        ("--tempo-window", "500ms", "duration must be at least 1s"),
        ("--tempo-window", "169h", "duration must be at most 168h"),
        ("--tempo-window", "1d", "expected a whole number and a unit"),
    ] {
        let output = run(&[
            "trace", TRACE, "--store", "tempo", flag, value, "--output", "json",
        ]);
        assert_eq!(output.status.code(), Some(2), "{value}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(message), "{value}: {stderr}");
        assert!(!stderr.contains("secret"), "{value}: {stderr}");
    }
}

#[test]
fn the_longest_and_shortest_windows_are_accepted() {
    for window in ["1s", "168h"] {
        let store = tempo(search_body(0, 0));
        let output = compare(&store.url, &["--tempo-window", window]);
        assert_eq!(output.status.code(), Some(0), "{window}: {output:?}");
    }
}

#[test]
fn the_next_command_repeats_the_tempo_flags() {
    let store = tempo(json!({"traces": []}).to_string());
    let output = run(&[
        "revisions",
        "--namespace",
        "demo",
        "--deployment",
        "checkout",
        "--store",
        "tempo",
        "--tempo-url",
        &store.url,
        "--tempo-window",
        "3h",
        "--output",
        "text",
    ]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains(&format!(
            "revgate doctor --namespace demo --deployment checkout --store tempo --tempo-url {} --tempo-window 3h\n",
            store.url
        )),
        "{text}"
    );
}

#[test]
fn revisions_counts_the_spans_of_each_revision_in_a_tempo_search() {
    let store = tempo(search_body(2, 5));
    let output = run(&[
        "revisions",
        "--namespace",
        "demo",
        "--deployment",
        "checkout",
        "--store",
        "tempo",
        "--tempo-url",
        &store.url,
        "--output",
        "json",
    ]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let counts: Vec<(Value, Value, Value)> = report(&output)["revisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["revision"].clone(),
                r["observed"].clone(),
                r["http_5xx"].clone(),
            )
        })
        .collect();
    assert_eq!(
        counts,
        [
            (json!(BASELINE), json!(100), json!(2)),
            (json!(CANDIDATE), json!(100), json!(5)),
        ]
    );
}

#[test]
fn mutation_partial_tempo_never_approves_enough_spans() {
    let mut body: Value = serde_json::from_str(&search_body(0, 0)).unwrap();
    for metrics in [
        json!({"completedJobs":1,"totalJobs":2}),
        json!({"completedJobs":2,"totalJobs":1}),
        json!({"completedJobs":0,"totalJobs":0}),
        json!({"completedJobs":1}),
        json!({"totalJobs":1}),
        json!({"completedJobs":"redaction-sentinel","totalJobs":1}),
        Value::Null,
    ] {
        body["metrics"] = metrics;
        let out = compare(&tempo(body.to_string()).url, &[]);
        assert_eq!(out.status.code(), Some(4), "{:?}", body["metrics"]);
        assert_eq!(report(&out)["status"], "query_failed");
        assert!(!String::from_utf8_lossy(&out.stdout).contains("redaction-sentinel"));
    }
    body.as_object_mut().unwrap().remove("metrics");
    assert_eq!(
        compare(&tempo(body.to_string()).url, &[]).status.code(),
        Some(4)
    );
}
