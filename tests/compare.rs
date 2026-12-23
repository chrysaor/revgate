#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Output;
use std::thread;
use std::time::{Duration, Instant};

use common::{FakeImbh, run_with_env};

use revgate::report::{COMPARE_SCHEMA, Status};
use serde_json::{Value, json};

const BASELINE: &str = "64b8d95f77";
const CANDIDATE: &str = "75bc9649b6";
const ROUTE: &str = "GET /checkout";

fn trace_id(revision: &str, index: usize) -> String {
    let prefix = if revision == BASELINE { 0xb } else { 0xc };
    format!("{prefix:x}{index:031x}")
}

fn row(revision: &str, index: usize, http_status: Value) -> Value {
    json!({
        "trace_id": trace_id(revision, index).to_uppercase(),
        "span_id": format!("{index:016X}"),
        "route": ROUTE,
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

fn with_ca_file(mut args: Vec<String>, path: &Path) -> Vec<String> {
    args.extend([
        "--imbh-ca-file".to_owned(),
        path.to_str().unwrap().to_owned(),
    ]);
    args
}

fn with(mut args: Vec<String>, flag: &str, value: &str) -> Vec<String> {
    let at = args.iter().position(|a| a == flag).unwrap();
    args[at + 1] = value.to_owned();
    args
}

fn run(args: &[String]) -> Output {
    run_with_env(args, &[])
}

fn json_stdout(output: &Output) -> Value {
    common::json_stdout(output, &schema())
}

fn schema() -> Value {
    serde_json::from_str(COMPARE_SCHEMA).unwrap()
}

fn tally(revision: &str, observed: u64, http_5xx: u64) -> Value {
    json!({ "revision": revision, "observed": observed, "http_5xx": http_5xx })
}

#[test]
fn no_failures_on_either_side_passes_with_exit_0() {
    let mut spans = rows(BASELINE, 100, |_| false);
    spans.extend(rows(CANDIDATE, 100, |_| false));
    let imbh = FakeImbh::serving(spans);

    let output = run_with_env(&base_args(None), &[("REVGATE_IMBH_URL", &imbh.url)]);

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
    let args = with(base_args(Some(&imbh.url)), "--timeout", "3s");

    let output = run(&args);
    let since_first_query = imbh.first_request_at().elapsed();

    assert_eq!(output.status.code(), Some(3));
    assert!(
        since_first_query < Duration::from_secs(3),
        "the command ended {since_first_query:?} after its first query with --timeout 3s"
    );
    assert!(imbh.request_count() > 1, "the command did not poll");
    let report = json_stdout(&output);
    assert_eq!(report["status"], "inconclusive");
    assert_eq!(report["reason"], "insufficient_spans");
    assert_eq!(report["expected_per_revision"], 100);
    assert_eq!(report["baseline"], tally(BASELINE, 100, 0));
    assert_eq!(report["candidate"], tally(CANDIDATE, 80, 0));
    for field in ["resolution_pp", "interval_pp", "warnings"] {
        assert!(report.get(field).is_none(), "{report}");
    }
}

fn interval(report: &Value) -> (f64, f64) {
    (
        report["interval_pp"]["low"].as_f64().unwrap(),
        report["interval_pp"]["high"].as_f64().unwrap(),
    )
}

#[test]
fn a_hundred_requests_cannot_resolve_half_a_point_and_the_warnings_leave_the_pass_and_exit_0() {
    let mut spans = rows(BASELINE, 100, |_| false);
    spans.extend(rows(CANDIDATE, 100, |_| false));
    let imbh = FakeImbh::serving(spans);
    let args = with(base_args(Some(&imbh.url)), "--max-delta-pp", "0.5");

    let output = run(&args);

    assert_eq!(output.status.code(), Some(0));
    let report = json_stdout(&output);
    assert_eq!(report["status"], "pass");
    assert_eq!(report["resolution_pp"].as_f64(), Some(1.0));
    assert_eq!(
        report["warnings"],
        json!(["allowance_below_resolution", "allowance_within_chance"])
    );
    let (low, high) = interval(&report);
    assert!((high - 2.704154483456848).abs() < 1e-9, "{report}");
    assert_eq!(low, -high);
}

#[test]
fn ten_thousand_requests_resolve_half_a_point_without_a_warning() {
    let mut spans = rows(BASELINE, 10_000, |_| false);
    spans.extend(rows(CANDIDATE, 10_000, |_| false));
    let imbh = FakeImbh::serving(spans);
    let args = with(
        with(base_args(Some(&imbh.url)), "--max-delta-pp", "0.5"),
        "--expected-per-revision",
        "10000",
    );

    let output = run(&args);

    assert_eq!(output.status.code(), Some(0));
    let report = json_stdout(&output);
    assert_eq!(report["status"], "pass");
    assert_eq!(report["resolution_pp"].as_f64(), Some(0.01));
    assert_eq!(report["warnings"], json!([]));
    let (low, high) = interval(&report);
    assert!(high < 0.5 && low == -high, "{report}");
}

#[test]
fn a_regression_that_chance_can_explain_still_exits_1() {
    let mut spans = rows(BASELINE, 100, |_| false);
    spans.extend(rows(CANDIDATE, 100, |i| i % 10 == 7));
    let imbh = FakeImbh::serving(spans);

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(1));
    let report = json_stdout(&output);
    assert_eq!(report["status"], "regression");
    assert_eq!(report["warnings"], json!(["allowance_within_chance"]));
    let (low, high) = interval(&report);
    assert!(low < 5.0 && 5.0 < high, "{report}");
}

#[test]
fn a_query_cut_off_by_the_timeout_judges_the_last_result() {
    let body = |candidates: usize| {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, candidates, |_| false));
        Value::Array(spans).to_string()
    };
    let (first, second) = (body(50), body(80));
    let imbh = FakeImbh::start(move |index| match index {
        0 => (200, first.clone()),
        1 => (200, second.clone()),
        _ => {
            thread::sleep(Duration::from_secs(6));
            (200, "[]".to_owned())
        }
    });
    let args = with(
        with(base_args(Some(&imbh.url)), "--timeout", "3s"),
        "--poll-interval",
        "200ms",
    );

    let output = run(&args);
    let since_first_query = imbh.first_request_at().elapsed();

    assert_eq!(output.status.code(), Some(3));
    assert!(
        since_first_query < Duration::from_secs(3),
        "the command ended {since_first_query:?} after its first query with --timeout 3s"
    );
    assert_eq!(imbh.request_count(), 3);
    assert_eq!(json_stdout(&output)["candidate"], tally(CANDIDATE, 80, 0));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("judging the last result"), "{stderr}");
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

    common::warm_up();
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
fn the_error_body_of_the_store_reaches_stderr_and_the_report_without_a_hidden_character() {
    let imbh = FakeImbh::start(|_| {
        (
            500,
            "boom\n::error::forged\r\u{1b}[31mred\u{2028}next\u{202e}".to_owned(),
        )
    });

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(4));
    let stderr = String::from_utf8(output.stderr.clone()).unwrap();
    assert!(stderr.contains("::error::forged"), "{stderr:?}");
    assert!(!stderr.chars().any(common::is_hidden), "{stderr:?}");
    assert!(
        stderr.lines().all(|line| line.starts_with("revgate: ")),
        "{stderr:?}"
    );
    let report = json_stdout(&output);
    let error = report["error"].as_str().unwrap();
    assert!(
        error.ends_with("boom\u{fffd}::error::forged\u{fffd}\u{fffd}[31mred\u{fffd}next\u{fffd}"),
        "{error:?}"
    );
}

#[test]
fn an_unparseable_response_is_a_query_failure_with_exit_4() {
    let imbh = FakeImbh::start(|_| (200, r#"{"rows":[]}"#.to_owned()));

    common::assert_query_failure(&run(&base_args(Some(&imbh.url))), &schema());
}

#[test]
fn an_unreachable_imbh_is_a_query_failure_with_exit_4() {
    let args = base_args(Some(&common::closed_endpoint()));
    common::assert_query_failure(&run(&args), &schema());
}

#[test]
fn a_negative_max_delta_is_rejected_by_the_rule_of_the_flag() {
    for value in ["-0", "-1", "-0.5"] {
        let mut args = base_args(Some("http://127.0.0.1:9"));
        let at = args.iter().position(|a| a == "--max-delta-pp").unwrap();
        args.splice(at..at + 2, [format!("--max-delta-pp={value}")]);

        let output = run(&args);

        assert_eq!(output.status.code(), Some(2), "{value}");
        assert!(output.stdout.is_empty(), "{value}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("max delta must be"), "{stderr}");
    }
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
        base_args(Some("https://")),
        base_args(Some("ftp://127.0.0.1:9")),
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
    for span in &mut spans {
        span["route"] = json!("GET /it's");
    }
    let imbh = FakeImbh::serving(spans);
    let args = with(base_args(Some(&imbh.url)), "--route", "GET /it's");

    let output = run(&args);

    assert_eq!(output.status.code(), Some(0));
    let sql = imbh.first_sql();
    let sql = sql.as_str();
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
            "hex(trace_id) AS trace_id, hex(span_id) AS span_id, name AS route, \
             json_get_str(resource, 'k8s.pod.label.pod-template-hash') AS revision, \
             json_get_num(attributes, 'http.response.status_code') AS http_status"
        ),
        "{sql}"
    );
}

fn with_attribute_flags(mut args: Vec<String>) -> Vec<String> {
    args.extend(
        [
            "--revision-attribute",
            "k8s.pod.label.app.kubernetes.io/version",
            "--run-id-attribute",
            "test.run",
            "--status-attribute",
            "status",
        ]
        .map(String::from),
    );
    args
}

fn columns_and_filters(sql: &str) -> (String, String) {
    let (columns, filters) = sql
        .strip_prefix("SELECT ")
        .and_then(|rest| rest.split_once(" FROM spans "))
        .unwrap();
    (columns.to_owned(), filters.to_owned())
}

#[test]
fn the_attribute_flags_name_the_attributes_that_imbh_reads() {
    let mut spans = rows(BASELINE, 100, |_| false);
    spans.extend(rows(CANDIDATE, 100, |_| false));
    let imbh = FakeImbh::serving(spans);

    let output = run(&with_attribute_flags(base_args(Some(&imbh.url))));

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let (columns, filters) = columns_and_filters(&imbh.first_sql());
    assert_eq!(
        columns,
        "hex(trace_id) AS trace_id, hex(span_id) AS span_id, name AS route, \
         json_get_str(resource, 'k8s.pod.label.app.kubernetes.io/version') AS revision, \
         json_get_num(attributes, 'status') AS http_status"
    );
    assert!(
        filters.contains("AND json_get_str(attributes, 'test.run') = 'smoke-42'"),
        "{filters}"
    );
    assert!(
        filters.contains(&format!(
            "AND json_get_str(resource, 'k8s.pod.label.app.kubernetes.io/version') IN ('{BASELINE}', '{CANDIDATE}')"
        )),
        "{filters}"
    );
    for default in [
        "k8s.pod.label.pod-template-hash",
        "revgate.run_id",
        "http.response.status_code",
    ] {
        assert!(!filters.contains(default), "{default}: {filters}");
    }
}

#[test]
fn the_attribute_names_can_come_from_the_environment() {
    let mut spans = rows(BASELINE, 100, |_| false);
    spans.extend(rows(CANDIDATE, 100, |_| false));
    let imbh = FakeImbh::serving(spans);

    let output = run_with_env(
        &base_args(Some(&imbh.url)),
        &[
            ("REVGATE_REVISION_ATTRIBUTE", "service.version"),
            ("REVGATE_RUN_ID_ATTRIBUTE", "test.run"),
            ("REVGATE_STATUS_ATTRIBUTE", "http.status_code"),
        ],
    );

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let (columns, filters) = columns_and_filters(&imbh.first_sql());
    assert!(
        columns.contains("json_get_str(resource, 'service.version') AS revision"),
        "{columns}"
    );
    assert!(
        columns.contains("json_get_num(attributes, 'http.status_code') AS http_status"),
        "{columns}"
    );
    assert!(
        filters.contains("json_get_str(attributes, 'test.run') = 'smoke-42'"),
        "{filters}"
    );
}

#[test]
fn an_attribute_name_outside_the_rule_is_an_argument_error_with_exit_2() {
    let imbh = FakeImbh::serving(Vec::new());
    for flag in [
        "--revision-attribute",
        "--run-id-attribute",
        "--status-attribute",
    ] {
        for name in ["", "a b", "x') OR 1=1 --", "a[0]", "caf\u{e9}"] {
            let mut args = base_args(Some(&imbh.url));
            args.extend([flag.to_owned(), name.to_owned()]);

            let output = run(&args);

            assert_eq!(output.status.code(), Some(2), "{flag} {name:?}");
            assert!(output.stdout.is_empty(), "{flag} {name:?}");
        }
    }
    assert_eq!(imbh.request_count(), 0);
}

#[test]
fn a_captured_request_header_is_not_a_run_id_attribute_because_it_holds_a_list() {
    let imbh = FakeImbh::serving(Vec::new());
    for name in [
        "http.request.header.x-revgate-run-id",
        "http.request.header.x_revgate_run_id",
    ] {
        let mut args = base_args(Some(&imbh.url));
        args.extend(["--run-id-attribute".to_owned(), name.to_owned()]);

        let output = run(&args);

        assert_eq!(output.status.code(), Some(2), "{name}");
        assert!(output.stdout.is_empty(), "{name}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("holds a list of strings")
                && stderr.contains("transform processor of the Collector"),
            "{stderr}"
        );
    }
    let mut args = base_args(Some(&imbh.url));
    args.extend([
        "--status-attribute".to_owned(),
        "http.request.header.status".to_owned(),
    ]);
    assert_eq!(run(&args).status.code(), Some(3));
}

#[test]
fn a_missing_status_names_the_status_attribute_that_the_flag_chose() {
    let mut spans = rows(BASELINE, 100, |_| false);
    spans.extend(rows(CANDIDATE, 99, |_| false));
    spans.push(row(CANDIDATE, 99, json!(null)));
    let imbh = FakeImbh::serving(spans);
    let mut args = base_args(Some(&imbh.url));
    args.extend(["--status-attribute".to_owned(), "status".to_owned()]);

    let output = run(&args);

    assert_eq!(output.status.code(), Some(4));
    let report = json_stdout(&output);
    let error = report["error"].as_str().unwrap();
    assert!(
        error.contains(": status is missing, or is neither a number nor a numeric string"),
        "{error}"
    );
    assert!(!error.contains("http.response.status_code"), "{error}");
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
    let in_rust: BTreeSet<String> = Status::COMPARE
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
        "resolution_pp": 1.0,
        "interval_pp": { "low": -1.8, "high": 4.1 },
        "warnings": ["allowance_within_chance"],
        "evidence": [{ "trace_id": trace_id(CANDIDATE, 1), "http_status": 500 }],
    });
    let validator = jsonschema::validator_for(&schema()).unwrap();
    assert!(validator.is_valid(&pass));
    let broken: [(&str, Value); 11] = [
        ("/resolution_pp", json!(0)),
        ("/interval_pp/high", json!(100.5)),
        ("/interval_pp", json!({ "low": -1.8 })),
        ("/warnings/0", json!("allowance_too_small")),
        (
            "/warnings",
            json!(["allowance_within_chance", "allowance_within_chance"]),
        ),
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
    for field in ["resolution_pp", "interval_pp", "warnings"] {
        let mut missing = pass.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(!validator.is_valid(&missing), "{missing}");
    }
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

    common::warm_up();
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

#[cfg(not(feature = "tls"))]
#[test]
fn without_tls_an_https_url_or_a_ca_file_is_an_argument_error_with_exit_2() {
    for args in [
        base_args(Some("https://127.0.0.1:9")),
        with_ca_file(base_args(Some("http://127.0.0.1:9")), Path::new("ca.pem")),
    ] {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(2), "args: {args:?}");
        assert!(output.stdout.is_empty(), "args: {args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("no TLS support"), "{stderr}");
    }
}

#[cfg(feature = "tls")]
mod over_tls {
    use std::fs;
    use std::io;
    use std::net::{IpAddr, TcpStream};
    use std::path::PathBuf;
    use std::sync::Arc;

    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
    use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
    use rustls::{ServerConfig, ServerConnection, StreamOwned};

    use super::*;

    const CA_FILE_LIMIT: usize = 1024 * 1024;
    const ECDSA_WITH_SHA256: &[u8] = &[
        0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02,
    ];
    const P256_PUBLIC_KEY: &[u8] = &[
        0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86,
        0x48, 0xce, 0x3d, 0x03, 0x01, 0x07,
    ];
    const COMMON_NAME: &[u8] = &[0x06, 0x03, 0x55, 0x04, 0x03];
    const BASIC_CONSTRAINTS: &[u8] = &[0x06, 0x03, 0x55, 0x1d, 0x13];
    const SUBJECT_ALT_NAME: &[u8] = &[0x06, 0x03, 0x55, 0x1d, 0x11];
    const TRUE: &[u8] = &[0x01, 0x01, 0xff];

    fn der(tag: u8, content: &[u8]) -> Vec<u8> {
        let length = content.len();
        let mut out = vec![tag];
        match length {
            0..0x80 => out.push(length as u8),
            0x80..0x100 => out.extend([0x81, length as u8]),
            _ => out.extend([0x82, (length >> 8) as u8, length as u8]),
        }
        out.extend_from_slice(content);
        out
    }

    fn sequence(parts: &[&[u8]]) -> Vec<u8> {
        der(0x30, &parts.concat())
    }

    fn bits(bytes: &[u8]) -> Vec<u8> {
        der(0x03, &[&[0], bytes].concat())
    }

    fn name(common_name: &str) -> Vec<u8> {
        let attribute = sequence(&[COMMON_NAME, &der(0x0c, common_name.as_bytes())]);
        sequence(&[&der(0x31, &attribute)])
    }

    fn pem(label: &str, der: &[u8]) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut text = String::new();
        for chunk in der.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
            for i in 0..4 {
                text.push(if i <= chunk.len() {
                    char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize])
                } else {
                    '='
                });
            }
        }
        let lines: Vec<&str> = text
            .as_bytes()
            .chunks(64)
            .map(|line| std::str::from_utf8(line).unwrap())
            .collect();
        format!(
            "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
            lines.join("\n")
        )
    }

    struct Key {
        pkcs8: Vec<u8>,
        pair: EcdsaKeyPair,
    }

    fn key() -> Key {
        let random = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random)
            .unwrap()
            .as_ref()
            .to_vec();
        let pair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &pkcs8, &random).unwrap();
        Key { pkcs8, pair }
    }

    fn certificate(
        subject: &str,
        subject_key: &Key,
        issuer: &str,
        issuer_key: &Key,
        extension: &[u8],
    ) -> Vec<u8> {
        let to_be_signed = sequence(&[
            &der(0xa0, &der(0x02, &[2])),
            &der(0x02, &[1]),
            ECDSA_WITH_SHA256,
            &name(issuer),
            &sequence(&[&der(0x17, b"250101000000Z"), &der(0x18, b"20991231235959Z")]),
            &name(subject),
            &sequence(&[
                P256_PUBLIC_KEY,
                &bits(subject_key.pair.public_key().as_ref()),
            ]),
            &der(0xa3, &sequence(&[extension])),
        ]);
        let signature = issuer_key
            .pair
            .sign(&SystemRandom::new(), &to_be_signed)
            .unwrap();
        sequence(&[&to_be_signed, ECDSA_WITH_SHA256, &bits(signature.as_ref())])
    }

    struct Authority {
        name: String,
        key: Key,
        certificate: Vec<u8>,
    }

    impl Authority {
        fn new(name: &str) -> Self {
            let key = key();
            let is_ca = sequence(&[BASIC_CONSTRAINTS, TRUE, &der(0x04, &sequence(&[TRUE]))]);
            let certificate = certificate(name, &key, name, &key, &is_ca);
            Self {
                name: name.to_owned(),
                key,
                certificate,
            }
        }

        fn server_for(&self, host: &str) -> Arc<ServerConfig> {
            let key = key();
            let alt_name = match host.parse::<IpAddr>() {
                Ok(IpAddr::V4(ip)) => der(0x87, &ip.octets()),
                _ => der(0x82, host.as_bytes()),
            };
            let alt_names = sequence(&[SUBJECT_ALT_NAME, &der(0x04, &sequence(&[&alt_name]))]);
            let certificate = certificate(host, &key, &self.name, &self.key, &alt_names);
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let config = ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from(certificate)],
                    PrivatePkcs8KeyDer::from(key.pkcs8).into(),
                )
                .unwrap();
            Arc::new(config)
        }

        fn pem(&self) -> String {
            pem("CERTIFICATE", &self.certificate)
        }
    }

    fn file(name: &str, contents: &[u8]) -> PathBuf {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        fs::write(&path, contents).unwrap();
        path
    }

    fn padded(pem: &str, size: usize) -> Vec<u8> {
        let mut bytes = pem.as_bytes().to_vec();
        bytes.resize(size, b'\n');
        bytes
    }

    fn imbh_behind_tls(server: Arc<ServerConfig>) -> FakeImbh {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 100, |_| false));
        let body = Value::Array(spans).to_string();
        FakeImbh::listen(
            "https",
            move |tcp| {
                let connection =
                    ServerConnection::new(Arc::clone(&server)).map_err(io::Error::other)?;
                Ok(StreamOwned::new(connection, tcp))
            },
            move |_| (200, body.clone()),
        )
    }

    fn query_error(output: &Output) -> String {
        assert_eq!(
            output.status.code(),
            Some(4),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report = json_stdout(output);
        assert_eq!(report["status"], "query_failed");
        report["error"].as_str().unwrap().to_owned()
    }

    #[test]
    fn a_ca_file_lets_compare_judge_imbh_behind_tls() {
        let authority = Authority::new("revgate test CA");
        let imbh = imbh_behind_tls(authority.server_for("127.0.0.1"));
        let ca_file = file("ca-judge.pem", authority.pem().as_bytes());
        let at_the_limit = file("ca-at-limit.pem", &padded(&authority.pem(), CA_FILE_LIMIT));

        let outputs = [
            run(&with_ca_file(base_args(Some(&imbh.url)), &ca_file)),
            run_with_env(
                &base_args(Some(&imbh.url)),
                &[("REVGATE_IMBH_CA_FILE", ca_file.to_str().unwrap())],
            ),
            run(&with_ca_file(base_args(Some(&imbh.url)), &at_the_limit)),
        ];

        for output in outputs {
            assert_eq!(
                output.status.code(),
                Some(0),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let report = json_stdout(&output);
            assert_eq!(report["status"], "pass");
            assert_eq!(report["baseline"], tally(BASELINE, 100, 0));
            assert_eq!(report["candidate"], tally(CANDIDATE, 100, 0));
        }
        assert_eq!(imbh.request_count(), 3);
    }

    fn clickhouse_behind_tls(server: Arc<ServerConfig>) -> FakeImbh {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 100, |_| false));
        let body = common::clickhouse_body(spans);
        FakeImbh::listen(
            "https",
            move |tcp| {
                let connection =
                    ServerConnection::new(Arc::clone(&server)).map_err(io::Error::other)?;
                Ok(StreamOwned::new(connection, tcp))
            },
            move |_| (200, body.clone()),
        )
    }

    fn clickhouse_args(url: &str, flag: &str, ca_file: &Path) -> Vec<String> {
        let mut args = base_args(None);
        args.extend(
            [
                "--store",
                "clickhouse",
                "--clickhouse-url",
                url,
                flag,
                ca_file.to_str().unwrap(),
            ]
            .map(String::from),
        );
        args
    }

    #[test]
    fn a_ca_file_lets_compare_judge_clickhouse_behind_tls_with_the_password_in_a_header() {
        let authority = Authority::new("revgate test CA");
        let clickhouse = clickhouse_behind_tls(authority.server_for("127.0.0.1"));
        let ca_file = file("ca-clickhouse.pem", authority.pem().as_bytes());
        let url = clickhouse.url.clone();
        let login = [
            ("REVGATE_CLICKHOUSE_USER", "reader"),
            ("REVGATE_CLICKHOUSE_PASSWORD", "tls-secret"),
        ];

        let flag = run_with_env(
            &clickhouse_args(&url, "--clickhouse-ca-file", &ca_file),
            &login,
        );
        let mut args = base_args(None);
        args.extend(["--store", "clickhouse", "--clickhouse-url", &url].map(String::from));
        let variable = run_with_env(
            &args,
            &[
                login[0],
                login[1],
                ("REVGATE_CLICKHOUSE_CA_FILE", ca_file.to_str().unwrap()),
            ],
        );

        for output in [flag, variable] {
            assert_eq!(output.status.code(), Some(0), "{output:?}");
            assert_eq!(json_stdout(&output)["status"], "pass");
        }
        let queries = clickhouse.clickhouse_queries();
        assert_eq!(queries.len(), 2);
        for query in queries {
            assert_eq!(query.header("x-clickhouse-key"), Some("tls-secret"));
            assert_eq!(query.param("table"), Some("otel_traces"));
        }
    }

    #[test]
    fn the_imbh_ca_file_does_not_make_clickhouse_trusted() {
        let authority = Authority::new("revgate test CA");
        let clickhouse = clickhouse_behind_tls(authority.server_for("127.0.0.1"));
        let ca_file = file("ca-clickhouse-imbh.pem", authority.pem().as_bytes());

        let error = query_error(&run(&clickhouse_args(
            &clickhouse.url,
            "--imbh-ca-file",
            &ca_file,
        )));

        assert!(error.starts_with("ClickHouse request to "), "{error}");
        assert!(
            error.contains("invalid peer certificate: UnknownIssuer"),
            "{error}"
        );
        assert_eq!(clickhouse.request_count(), 0);
    }

    #[test]
    fn a_certificate_from_an_untrusted_ca_is_a_query_failure_with_exit_4() {
        let imbh = imbh_behind_tls(Authority::new("revgate test CA").server_for("127.0.0.1"));
        let other_ca = file(
            "ca-other.pem",
            Authority::new("revgate test CA").pem().as_bytes(),
        );

        for (args, reason) in [
            (base_args(Some(&imbh.url)), "UnknownIssuer"),
            (
                with_ca_file(base_args(Some(&imbh.url)), &other_ca),
                "BadSignature",
            ),
        ] {
            let error = query_error(&run(&args));
            assert!(
                error.contains(&format!("invalid peer certificate: {reason}")),
                "{error}"
            );
        }
        assert_eq!(imbh.request_count(), 0);
    }

    #[test]
    fn a_certificate_for_another_host_is_a_query_failure_with_exit_4() {
        let authority = Authority::new("revgate test CA");
        let imbh = imbh_behind_tls(authority.server_for("imbh.example.com"));
        let ca_file = file("ca-host.pem", authority.pem().as_bytes());

        let error = query_error(&run(&with_ca_file(base_args(Some(&imbh.url)), &ca_file)));

        assert!(error.contains("not valid for name"), "{error}");
        assert_eq!(imbh.request_count(), 0);
    }

    #[test]
    fn a_stalled_tls_handshake_still_ends_within_the_timeout() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            let held: Vec<TcpStream> = listener.incoming().map(Result::unwrap).collect();
            drop(held);
        });
        let args = with(base_args(Some(&url)), "--timeout", "1s");

        common::warm_up();
        let started = Instant::now();
        let output = run(&args);
        let elapsed = started.elapsed();

        let error = query_error(&output);
        assert!(error.contains("timeout"), "{error}");
        assert!(elapsed < Duration::from_millis(1800), "took {elapsed:?}");
    }

    #[test]
    fn a_ca_file_that_cannot_be_read_or_holds_no_certificate_is_an_argument_error_with_exit_2() {
        let ca = Authority::new("revgate test CA").pem();
        let cases = [
            (
                Path::new(env!("CARGO_TARGET_TMPDIR")).join("ca-missing.pem"),
                "cannot read",
            ),
            (PathBuf::from(env!("CARGO_TARGET_TMPDIR")), "cannot read"),
            (
                file("ca-text.pem", b"not a certificate\n"),
                "holds no PEM certificate",
            ),
            (
                file("ca-key.pem", pem("PRIVATE KEY", &key().pkcs8).as_bytes()),
                "holds no PEM certificate",
            ),
            (
                file("ca-cut.pem", &ca.as_bytes()[..ca.len() / 2]),
                "is not valid PEM",
            ),
            (
                file("ca-large.pem", &padded(&ca, CA_FILE_LIMIT + 1)),
                "is larger than 1 MiB",
            ),
        ];
        for (path, cause) in cases {
            let output = run(&with_ca_file(base_args(Some("https://127.0.0.1:9")), &path));
            assert_eq!(output.status.code(), Some(2), "{path:?}");
            assert!(output.stdout.is_empty(), "{path:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains(path.to_str().unwrap()), "{stderr}");
            assert!(stderr.contains(cause), "{stderr}");
        }
    }
}

mod text {
    use super::*;
    use common::{assert_rate, field, next_commands, row, text_stdout, with_output};

    fn both(args: &[String], vars: &[(&str, &str)]) -> (Output, Value, String) {
        let json = run_with_env(&with_output(args, "json"), vars);
        let text = run_with_env(&with_output(args, "text"), vars);
        assert_eq!(text.status.code(), json.status.code());
        (text.clone(), json_stdout(&json), text_stdout(&text))
    }

    fn assert_tally(text: &str, tally: &Value, role: &str) {
        let words = row(text, tally["revision"].as_str().unwrap());
        assert_eq!(words.len(), 5, "{words:?}");
        assert_eq!(words[1], tally["observed"].to_string());
        assert_eq!(words[2], tally["http_5xx"].to_string());
        assert_rate(words[3], &tally["http_5xx"], &tally["observed"]);
        assert_eq!(words[4], role);
    }

    fn points(shown: &str) -> f64 {
        shown.strip_suffix(" pp").unwrap().parse().unwrap()
    }

    fn without_output(args: &[String]) -> Vec<String> {
        let mut args = args.to_vec();
        if let Some(at) = args.iter().position(|a| a == "--output") {
            args.drain(at..at + 2);
        }
        args
    }

    #[test]
    fn markdown_wraps_the_text_under_the_status_with_the_exit_code_of_the_json() {
        let mut spans = rows(BASELINE, 100, |i| i < 2);
        spans.extend(rows(CANDIDATE, 100, |i| i % 10 == 7));
        let imbh = FakeImbh::serving(spans);
        let args = base_args(Some(&imbh.url));
        let (output, _, text) = both(&args, &[]);
        for markdown in [
            run_with_env(&with_output(&args, "markdown"), &[]),
            run_with_env(&without_output(&args), &[("REVGATE_OUTPUT", "markdown")]),
        ] {
            assert_eq!(markdown.status.code(), output.status.code());
            assert_eq!(
                String::from_utf8(markdown.stdout).unwrap(),
                format!("**REGRESSION**\n\n```text\n{text}```\n")
            );
        }
    }

    #[test]
    fn a_regression_shows_every_value_of_the_json_and_the_trace_command_of_its_evidence() {
        let mut spans = rows(BASELINE, 100, |i| i < 2);
        spans.extend(rows(CANDIDATE, 100, |i| i % 10 == 7));
        let imbh = FakeImbh::serving(spans);

        let (output, json, text) = both(&base_args(Some(&imbh.url)), &[]);

        assert_eq!(output.status.code(), Some(1));
        assert!(text.starts_with("REGRESSION  "), "{text}");
        assert_tally(&text, &json["baseline"], "baseline");
        assert_tally(&text, &json["candidate"], "candidate");
        let delta = points(field(&text, "difference").unwrap());
        assert!((delta - json["delta_pp"].as_f64().unwrap()).abs() <= 0.005);
        assert!(field(&text, "difference").unwrap().starts_with('+'));
        assert_eq!(
            points(field(&text, "allowed").unwrap()),
            json["max_delta_pp"].as_f64().unwrap()
        );
        assert_eq!(
            field(&text, "expected").unwrap(),
            format!("{} spans per revision", json["expected_per_revision"])
        );
        let evidence: Vec<Value> = text
            .lines()
            .map(str::split_whitespace)
            .filter_map(|mut words| {
                let id = words.next()?;
                (id.len() == 32 && words.next() == Some("HTTP")).then(|| {
                    json!({"trace_id": id, "http_status": words.next().unwrap().parse::<u16>().unwrap()})
                })
            })
            .collect();
        assert_eq!(Value::Array(evidence), json["evidence"]);
        let first = json["evidence"][0]["trace_id"].as_str().unwrap();
        assert_eq!(
            next_commands(&text),
            [format!("revgate trace {first} --imbh-url {}", imbh.url)]
        );
    }

    #[test]
    fn a_pass_says_the_rate_did_not_rise_and_has_no_next_command_without_evidence() {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 100, |_| false));
        let imbh = FakeImbh::serving(spans);

        let (output, json, text) = both(&base_args(Some(&imbh.url)), &[]);

        assert_eq!(output.status.code(), Some(0));
        assert!(
            text.starts_with("PASS  the 5xx rate of the candidate did not rise"),
            "{text}"
        );
        assert_tally(&text, &json["baseline"], "baseline");
        assert_tally(&text, &json["candidate"], "candidate");
        assert_eq!(field(&text, "difference"), Some("0 pp"));
        assert!(!text.contains("evidence"), "{text}");
        assert!(next_commands(&text).is_empty(), "{text}");
    }

    #[test]
    fn an_inconclusive_run_names_the_short_revision_and_the_doctor_command() {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 80, |_| false));
        let imbh = FakeImbh::serving(spans);
        let args = with(base_args(Some(&imbh.url)), "--timeout", "1s");

        let (output, json, text) = both(&args, &[]);

        assert_eq!(output.status.code(), Some(3));
        assert_eq!(
            text.lines().next(),
            Some("INCONCLUSIVE  fewer spans than expected: the candidate has 80 of 100")
        );
        assert_tally(&text, &json["baseline"], "baseline");
        assert_tally(&text, &json["candidate"], "candidate");
        assert_eq!(field(&text, "difference"), None);
        assert_eq!(
            next_commands(&text),
            [format!(
                "revgate doctor --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout' --imbh-url {}",
                imbh.url
            )]
        );
    }

    #[test]
    fn a_warning_is_a_line_that_starts_with_the_word_and_the_values_are_those_of_the_json() {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 100, |_| false));
        let imbh = FakeImbh::serving(spans);
        let args = with(base_args(Some(&imbh.url)), "--max-delta-pp", "0.5");

        let (output, json, text) = both(&args, &[]);

        assert_eq!(output.status.code(), Some(0));
        assert!(text.starts_with("PASS  "), "{text}");
        assert_eq!(field(&text, "resolution"), Some("1 pp per failed request"));
        assert_eq!(json["resolution_pp"].as_f64(), Some(1.0));
        let shown = field(&text, "interval").unwrap();
        let (low, high) = shown
            .strip_suffix(" pp (95%)")
            .and_then(|range| range.split_once(" to "))
            .unwrap();
        let (low, high): (f64, f64) = (low.parse().unwrap(), high.parse().unwrap());
        assert!(
            (low - json["interval_pp"]["low"].as_f64().unwrap()).abs() <= 0.005,
            "{shown}"
        );
        assert!(
            (high - json["interval_pp"]["high"].as_f64().unwrap()).abs() <= 0.005,
            "{shown}"
        );
        let warnings: Vec<&str> = text
            .lines()
            .filter_map(|line| line.strip_prefix("  warning  "))
            .collect();
        assert_eq!(
            warnings,
            [
                "the allowance is below the resolution: one failed request decides the verdict",
                "the allowance is inside the interval: chance alone can decide the verdict at these counts",
            ]
        );
        assert_eq!(json["warnings"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_run_without_a_warning_shows_no_warning_line() {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 100, |_| false));
        let imbh = FakeImbh::serving(spans);

        let (_, json, text) = both(&base_args(Some(&imbh.url)), &[]);

        assert_eq!(json["warnings"], json!([]));
        assert!(!text.contains("warning"), "{text}");
        assert_eq!(field(&text, "interval"), Some("-2.7 to +2.7 pp (95%)"));
    }

    #[test]
    fn a_query_failure_shows_its_error() {
        let imbh = FakeImbh::start(|_| (500, "boom".to_owned()));

        let (output, json, text) = both(&base_args(Some(&imbh.url)), &[]);

        assert_eq!(output.status.code(), Some(4));
        assert!(text.starts_with("QUERY FAILED  "), "{text}");
        assert_eq!(field(&text, "error"), json["error"].as_str());
        assert!(next_commands(&text).is_empty(), "{text}");
    }

    #[test]
    fn without_output_a_pipe_gets_json_and_revgate_output_chooses_text() {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 100, |_| false));
        let imbh = FakeImbh::serving(spans);
        let mut args = base_args(Some(&imbh.url));
        let at = args.iter().position(|a| a == "--output").unwrap();
        args.drain(at..at + 2);

        let piped = run(&args);
        let auto = run(&with_output(&args, "auto"));
        let chosen = run_with_env(&args, &[("REVGATE_OUTPUT", "text")]);
        let flag_wins = run_with_env(&with_output(&args, "json"), &[("REVGATE_OUTPUT", "text")]);

        assert_eq!(json_stdout(&piped)["status"], "pass");
        assert_eq!(json_stdout(&auto)["status"], "pass");
        assert!(text_stdout(&chosen).starts_with("PASS  "));
        assert_eq!(json_stdout(&flag_wins)["status"], "pass");
        let bad = run_with_env(&args, &[("REVGATE_OUTPUT", "yaml")]);
        assert_eq!(bad.status.code(), Some(2));
        assert!(bad.stdout.is_empty());
    }

    #[test]
    fn the_next_command_repeats_the_attribute_flags_of_the_command_line_only() {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 100, |i| i == 3));
        let imbh = FakeImbh::serving(spans);
        let mut args = with_output(&base_args(None), "text");
        args.extend(["--status-attribute".to_owned(), "status".to_owned()]);

        let text = text_stdout(&run_with_env(
            &args,
            &[
                ("REVGATE_IMBH_URL", &imbh.url),
                ("REVGATE_RUN_ID_ATTRIBUTE", "test.run"),
            ],
        ));

        let id = trace_id(CANDIDATE, 3);
        assert_eq!(
            next_commands(&text),
            [format!("revgate trace {id} --status-attribute status")]
        );
    }

    #[test]
    fn the_next_command_repeats_no_value_from_the_environment_and_no_credential() {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 100, |i| i == 3));
        let imbh = FakeImbh::serving(spans);
        let args = with_output(&base_args(None), "text");

        let from_env = text_stdout(&run_with_env(&args, &[("REVGATE_IMBH_URL", &imbh.url)]));
        let with_user = imbh.url.replace("http://", "http://user:s3cret@");
        let with_credential = text_stdout(&run(&with_output(&base_args(Some(&with_user)), "text")));

        let id = trace_id(CANDIDATE, 3);
        assert_eq!(next_commands(&from_env), [format!("revgate trace {id}")]);
        assert_eq!(
            next_commands(&with_credential),
            [format!("revgate trace {id}"), "add --imbh-url".to_owned()]
        );
        assert!(!with_credential.contains("s3cret"), "{with_credential}");
    }

    #[test]
    fn a_missing_revision_names_the_command_that_lists_the_revisions() {
        let args: Vec<String> = base_args(None)
            .into_iter()
            .filter(|a| a != "--baseline" && a != BASELINE && a != "--candidate" && a != CANDIDATE)
            .collect();

        let output = run(&with_output(&args, "text"));

        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("--baseline <BASELINE>"), "{stderr}");
        assert_eq!(
            stderr
                .matches("tip: `revgate revisions --namespace")
                .count(),
            1,
            "{stderr}"
        );
    }
}

mod terminal {
    use super::*;
    use common::{on_terminal, with_output};

    fn regression_args(imbh: &FakeImbh) -> Vec<String> {
        let mut args = base_args(Some(&imbh.url));
        let at = args.iter().position(|a| a == "--output").unwrap();
        args.drain(at..at + 2);
        args
    }

    fn imbh() -> FakeImbh {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 100, |i| i < 10));
        FakeImbh::serving(spans)
    }

    #[test]
    fn a_terminal_gets_the_text_with_a_colored_status_and_warning_after_the_progress() {
        let imbh = imbh();
        let args = regression_args(&imbh);
        let piped = run(&with_output(&args, "text"));

        let (code, shown) = on_terminal(&args, &[]);

        assert_eq!(code, Some(1));
        let progress = String::from_utf8(piped.stderr).unwrap();
        let text = String::from_utf8(piped.stdout).unwrap();
        assert!(text.contains("\n  warning  "), "{text}");
        let colored = text
            .replacen("REGRESSION", "\u{1b}[1;31mREGRESSION\u{1b}[0m", 1)
            .replace("\n  warning  ", "\n  \u{1b}[1;33mwarning\u{1b}[0m  ");
        assert_eq!(shown, format!("{progress}{colored}"));
    }

    #[test]
    fn no_color_and_a_dumb_terminal_get_the_text_without_color() {
        let imbh = imbh();
        let args = regression_args(&imbh);
        let piped = run(&with_output(&args, "text"));
        let want = format!(
            "{}{}",
            String::from_utf8(piped.stderr).unwrap(),
            String::from_utf8(piped.stdout).unwrap()
        );

        for vars in [[("NO_COLOR", "1")], [("TERM", "dumb")]] {
            assert_eq!(
                on_terminal(&args, &vars),
                (Some(1), want.clone()),
                "{vars:?}"
            );
        }
        let (_, empty) = on_terminal(&args, &[("NO_COLOR", "")]);
        assert!(empty.contains("\u{1b}[1;31mREGRESSION\u{1b}[0m"), "{empty}");
    }

    #[test]
    fn json_on_a_terminal_is_still_json_and_schema_ignores_the_terminal() {
        let imbh = imbh();
        let (code, shown) = on_terminal(&with_output(&regression_args(&imbh), "json"), &[]);
        assert_eq!(code, Some(1));
        let (_, json) = shown.split_once('\n').unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(json).unwrap()["status"],
            "regression"
        );

        let (code, shown) = on_terminal(&["schema".to_owned(), "compare".to_owned()], &[]);
        assert_eq!(code, Some(0));
        assert_eq!(shown, revgate::report::COMPARE_SCHEMA);
    }
}

mod one_route {
    use super::*;
    use common::with_output;

    fn both(spans: Vec<Value>, flag: Option<(&str, &str)>) -> (Option<i32>, String, String) {
        let imbh = FakeImbh::serving(spans);
        let mut args = base_args(Some(&imbh.url));
        if let Some((flag, value)) = flag {
            args = with(args, flag, value);
        }
        let json = run(&with_output(&args, "json"));
        let text = run(&with_output(&args, "text"));
        assert_eq!(json.status.code(), text.status.code());
        let shown = |output: &Output| {
            String::from_utf8(output.stdout.clone())
                .unwrap()
                .replace(&imbh.url, "IMBH")
        };
        (json.status.code(), shown(&json), shown(&text))
    }

    fn regression() -> Vec<Value> {
        let mut spans = rows(BASELINE, 100, |i| i < 2);
        spans.extend(rows(CANDIDATE, 100, |i| i % 10 == 7));
        spans
    }

    fn pass() -> Vec<Value> {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 100, |_| false));
        spans
    }

    #[test]
    fn a_regression_of_one_route_keeps_the_bytes_it_had_before_several_routes() {
        let (code, json, text) = both(regression(), None);

        assert_eq!(code, Some(1));
        assert_eq!(
            json,
            concat!(
                r#"{"schema_version":1,"status":"regression","expected_per_revision":100,"#,
                r#""baseline":{"revision":"64b8d95f77","observed":100,"http_5xx":2},"#,
                r#""candidate":{"revision":"75bc9649b6","observed":100,"http_5xx":10},"#,
                r#""delta_pp":8.0,"max_delta_pp":5.0,"resolution_pp":1.0,"#,
                r#""interval_pp":{"low":0.988362952597098,"high":14.697911557206822},"#,
                r#""warnings":["allowance_within_chance"],"evidence":["#,
                r#"{"trace_id":"c0000000000000000000000000000007","http_status":500},"#,
                r#"{"trace_id":"c0000000000000000000000000000011","http_status":500},"#,
                r#"{"trace_id":"c000000000000000000000000000001b","http_status":500}]}"#,
                "\n"
            )
        );
        assert_eq!(
            text,
            "REGRESSION  the 5xx rate of the candidate rose by more than the allowance

  revision    requests  5xx    rate
  64b8d95f77       100    2   2.00%  baseline
  75bc9649b6       100   10  10.00%  candidate

  difference  +8 pp
  allowed     5 pp
  resolution  1 pp per failed request
  interval    +0.99 to +14.7 pp (95%)
  expected    100 spans per revision

  warning  the allowance is inside the interval: chance alone can decide the verdict at these counts

  evidence
    c0000000000000000000000000000007  HTTP 500
    c0000000000000000000000000000011  HTTP 500
    c000000000000000000000000000001b  HTTP 500

next
  revgate trace c0000000000000000000000000000007 --imbh-url IMBH
"
        );
    }

    #[test]
    fn a_pass_of_one_route_keeps_the_bytes_it_had_before_several_routes() {
        let (code, json, text) = both(pass(), None);

        assert_eq!(code, Some(0));
        assert_eq!(
            json,
            concat!(
                r#"{"schema_version":1,"status":"pass","expected_per_revision":100,"#,
                r#""baseline":{"revision":"64b8d95f77","observed":100,"http_5xx":0},"#,
                r#""candidate":{"revision":"75bc9649b6","observed":100,"http_5xx":0},"#,
                r#""delta_pp":0.0,"max_delta_pp":5.0,"resolution_pp":1.0,"#,
                r#""interval_pp":{"low":-2.7041544834568483,"high":2.7041544834568483},"#,
                r#""warnings":[],"evidence":[]}"#,
                "\n"
            )
        );
        assert_eq!(
            text,
            "PASS  the 5xx rate of the candidate did not rise

  revision    requests  5xx   rate
  64b8d95f77       100    0  0.00%  baseline
  75bc9649b6       100    0  0.00%  candidate

  difference  0 pp
  allowed     5 pp
  resolution  1 pp per failed request
  interval    -2.7 to +2.7 pp (95%)
  expected    100 spans per revision
"
        );
    }

    #[test]
    fn an_inconclusive_route_keeps_the_bytes_it_had_before_several_routes() {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 80, |_| false));

        let (code, json, text) = both(spans, Some(("--timeout", "1s")));

        assert_eq!(code, Some(3));
        assert_eq!(
            json,
            concat!(
                r#"{"schema_version":1,"status":"inconclusive","reason":"insufficient_spans","#,
                r#""expected_per_revision":100,"#,
                r#""baseline":{"revision":"64b8d95f77","observed":100,"http_5xx":0},"#,
                r#""candidate":{"revision":"75bc9649b6","observed":80,"http_5xx":0},"#,
                r#""max_delta_pp":5.0,"evidence":[]}"#,
                "\n"
            )
        );
        assert_eq!(
            text,
            "INCONCLUSIVE  fewer spans than expected: the candidate has 80 of 100

  revision    requests  5xx   rate
  64b8d95f77       100    0  0.00%  baseline
  75bc9649b6        80    0  0.00%  candidate

  allowed   5 pp
  expected  100 spans per revision

next
  revgate doctor --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout' --imbh-url IMBH
"
        );
    }

    #[test]
    fn conflicting_rows_of_one_route_keep_the_bytes_they_had_before_several_routes() {
        let mut spans = pass();
        spans.push(row(CANDIDATE, 7, json!(500.0)));

        let (code, json, text) = both(spans, None);

        let error = "IMBH row 200: trace_id c0000000000000000000000000000007 span_id 0000000000000007 \
                     has revision 75bc9649b6 and status 500, and an earlier row of the same span has \
                     revision 75bc9649b6 and status 200";
        assert_eq!(code, Some(4));
        assert_eq!(
            json,
            format!(r#"{{"schema_version":1,"status":"query_failed","error":"{error}"}}"#) + "\n"
        );
        assert_eq!(
            text,
            format!("QUERY FAILED  the query to the trace store failed\n\n  error  {error}\n")
        );
    }
}

mod several_routes {
    use super::*;
    use common::{next_commands, text_stdout, with_output};

    const CART: &str = "POST /cart";

    fn routed(
        route: &str,
        offset: usize,
        revision: &str,
        count: usize,
        failing: impl Fn(usize) -> bool,
    ) -> Vec<Value> {
        (0..count)
            .map(|i| {
                let mut row = row(
                    revision,
                    offset + i,
                    json!(if failing(i) { 500.0 } else { 200.0 }),
                );
                row["route"] = json!(route);
                row
            })
            .collect()
    }

    fn checkout_pass() -> Vec<Value> {
        let mut spans = routed(ROUTE, 0, BASELINE, 100, |_| false);
        spans.extend(routed(ROUTE, 0, CANDIDATE, 100, |_| false));
        spans
    }

    fn cart_regression() -> Vec<Value> {
        let mut spans = routed(CART, 0x1000, BASELINE, 100, |i| i < 2);
        spans.extend(routed(CART, 0x1000, CANDIDATE, 100, |i| i % 10 == 7));
        spans
    }

    fn cart_short() -> Vec<Value> {
        let mut spans = routed(CART, 0x1000, BASELINE, 100, |_| false);
        spans.extend(routed(CART, 0x1000, CANDIDATE, 80, |_| false));
        spans
    }

    fn args(url: &str, routes: &[&str]) -> Vec<String> {
        let mut args = base_args(Some(url));
        let at = args.iter().position(|a| a == "--route").unwrap();
        args.drain(at..at + 2);
        for route in routes {
            args.extend(["--route".to_owned(), (*route).to_owned()]);
        }
        args
    }

    fn snapshot(url: &str, routes: &[&str]) -> Output {
        run(&with(args(url, routes), "--poll-interval", "11s"))
    }

    fn alone(route: &str, spans: Vec<Value>) -> Value {
        let imbh = FakeImbh::serving(spans);
        let output = snapshot(&imbh.url, &[route]);
        assert_eq!(imbh.request_count(), 1);
        let mut report = json_stdout(&output);
        let object = report.as_object_mut().unwrap();
        for key in ["schema_version", "expected_per_revision", "max_delta_pp"] {
            object.remove(key);
        }
        object.insert("route".to_owned(), json!(route));
        report
    }

    #[test]
    fn a_regression_on_one_of_two_routes_exits_1_and_names_that_route() {
        let mut spans = checkout_pass();
        spans.extend(cart_regression());
        let imbh = FakeImbh::serving(spans);

        let output = run(&args(&imbh.url, &[ROUTE, CART]));

        assert_eq!(output.status.code(), Some(1));
        let report = json_stdout(&output);
        assert!(
            String::from_utf8(output.stdout.clone())
                .unwrap()
                .starts_with(concat!(
                    r#"{"schema_version":1,"status":"regression","expected_per_revision":100,"#,
                    r#""max_delta_pp":5.0,"routes":[{"route":"GET /checkout","status":"pass","#
                )),
            "{report}"
        );
        assert_eq!(report["routes"][0], alone(ROUTE, checkout_pass()));
        assert_eq!(report["routes"][1], alone(CART, cart_regression()));
        assert_eq!(report["routes"][1]["status"], "regression");
        assert_eq!(report["routes"].as_array().unwrap().len(), 2);
        assert_eq!(imbh.request_count(), 1);
    }

    #[test]
    fn the_routes_keep_the_order_of_the_command_line() {
        let mut spans = checkout_pass();
        spans.extend(cart_regression());
        let imbh = FakeImbh::serving(spans);

        let report = json_stdout(&run(&args(&imbh.url, &[CART, ROUTE])));

        assert_eq!(report["routes"][0]["route"], CART);
        assert_eq!(report["routes"][1]["route"], ROUTE);
    }

    #[test]
    fn one_query_asks_for_every_route() {
        let imbh = FakeImbh::serving(Vec::new());

        let output = run(&with(
            args(&imbh.url, &[ROUTE, "GET /o'brien"]),
            "--timeout",
            "1s",
        ));

        assert_eq!(output.status.code(), Some(3));
        let sql = imbh.first_sql();
        assert!(sql.contains("name AS route"), "{sql}");
        assert!(
            sql.contains("AND name IN ('GET /checkout', 'GET /o''brien') AND"),
            "{sql}"
        );
    }

    #[test]
    fn a_route_short_of_spans_is_inconclusive_and_the_other_is_judged_on_its_spans() {
        let mut spans = checkout_pass();
        spans.extend(cart_short());
        let imbh = FakeImbh::serving(spans);

        let output = snapshot(&imbh.url, &[ROUTE, CART]);

        assert_eq!(output.status.code(), Some(3));
        let report = json_stdout(&output);
        assert_eq!(report["status"], "inconclusive");
        assert_eq!(imbh.request_count(), 1);
        assert_eq!(report["routes"][0], alone(ROUTE, checkout_pass()));
        assert_eq!(report["routes"][1], alone(CART, cart_short()));
        assert_eq!(report["routes"][0]["status"], "pass");
        assert_eq!(report["routes"][1]["candidate"]["observed"], 80);
        assert_eq!(report["routes"][1]["reason"], "insufficient_spans");
    }

    #[test]
    fn polling_goes_on_until_every_route_has_its_spans() {
        let mut first = checkout_pass();
        first.extend(cart_short());
        let first = Value::Array(first).to_string();
        let mut later = checkout_pass();
        later.extend(cart_regression());
        let later = Value::Array(later).to_string();
        let imbh = FakeImbh::start(move |index| {
            (
                200,
                if index == 0 {
                    first.clone()
                } else {
                    later.clone()
                },
            )
        });

        let output = run(&args(&imbh.url, &[ROUTE, CART]));

        assert_eq!(output.status.code(), Some(1));
        assert_eq!(imbh.request_count(), 2);
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("query 1: 1 of 2 routes have 100 spans of each revision"),
            "{stderr}"
        );
        assert!(
            stderr.contains("query 2: 2 of 2 routes have 100 spans of each revision"),
            "{stderr}"
        );
    }

    #[test]
    fn a_regression_outweighs_an_inconclusive_route() {
        let mut spans = cart_regression();
        let mut short = routed("GET /slow", 0x2000, BASELINE, 100, |_| false);
        short.extend(routed("GET /slow", 0x2000, CANDIDATE, 10, |_| false));
        spans.extend(short);
        let imbh = FakeImbh::serving(spans);

        let output = run(&with(
            args(&imbh.url, &["GET /slow", CART]),
            "--timeout",
            "1s",
        ));

        assert_eq!(output.status.code(), Some(1));
        let report = json_stdout(&output);
        assert_eq!(report["status"], "regression");
        assert_eq!(report["routes"][0]["status"], "inconclusive");
    }

    #[test]
    fn every_route_that_passes_makes_the_run_pass() {
        let mut spans = checkout_pass();
        let mut cart = routed(CART, 0x1000, BASELINE, 100, |_| false);
        cart.extend(routed(CART, 0x1000, CANDIDATE, 100, |i| i < 3));
        spans.extend(cart);
        let imbh = FakeImbh::serving(spans);

        let output = run(&args(&imbh.url, &[ROUTE, CART]));

        assert_eq!(output.status.code(), Some(0));
        let report = json_stdout(&output);
        assert_eq!(report["status"], "pass");
        assert_eq!(report["routes"][1]["evidence"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn a_route_given_twice_or_33_routes_are_an_argument_error_with_exit_2() {
        let imbh = FakeImbh::serving(Vec::new());
        let many: Vec<String> = (0..33).map(|i| format!("GET /{i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        for (routes, message) in [
            (
                vec![ROUTE, CART, ROUTE],
                "--route 'GET /checkout' is given twice",
            ),
            (many, "at most 32 --route values, got 33"),
        ] {
            let output = run(&args(&imbh.url, &routes));

            assert_eq!(output.status.code(), Some(2));
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(stderr.contains(message), "{stderr}");
            assert!(output.stdout.is_empty());
        }
        assert_eq!(imbh.request_count(), 0);
    }

    #[test]
    fn a_row_of_a_route_that_was_not_asked_for_is_a_query_failure_that_does_not_repeat_its_name() {
        let mut spans = checkout_pass();
        let mut stray = row(CANDIDATE, 0x3000, json!(200.0));
        stray["route"] = json!("GET /secret-\u{1b}[31m");
        spans.push(stray);
        for routes in [vec![ROUTE], vec![ROUTE, CART]] {
            let imbh = FakeImbh::serving(spans.clone());

            let output = run(&args(&imbh.url, &routes));

            assert_eq!(output.status.code(), Some(4));
            let report = json_stdout(&output);
            let error = report["error"].as_str().unwrap();
            assert!(
                error.contains("route is not one of the --route values"),
                "{error}"
            );
            assert!(!error.contains("secret"), "{error}");
            assert!(!String::from_utf8_lossy(&output.stderr).contains("secret"));
        }
    }

    #[test]
    fn rows_of_one_span_on_two_routes_are_a_query_failure_that_names_both() {
        let mut spans = checkout_pass();
        spans.extend(cart_regression());
        let mut twin = row(CANDIDATE, 7, json!(200.0));
        twin["route"] = json!(CART);
        spans.push(twin);
        let imbh = FakeImbh::serving(spans);

        let output = run(&args(&imbh.url, &[ROUTE, CART]));

        assert_eq!(output.status.code(), Some(4));
        let error = json_stdout(&output)["error"].as_str().unwrap().to_owned();
        assert!(
            error.ends_with(&format!(
                "trace_id {} span_id {:016x} has route 'POST /cart', revision {CANDIDATE}, and status 200, \
                 and an earlier row of the same span has route 'GET /checkout', revision {CANDIDATE}, and status 200",
                trace_id(CANDIDATE, 7),
                7
            )),
            "{error}"
        );
    }

    #[test]
    fn the_text_shows_the_worst_route_first_and_every_route_as_it_would_show_alone() {
        let mut spans = checkout_pass();
        spans.extend(cart_regression());
        let imbh = FakeImbh::serving(spans);

        let output = run(&with_output(&args(&imbh.url, &[ROUTE, CART]), "text"));

        assert_eq!(output.status.code(), Some(1));
        let text = text_stdout(&output).replace(&imbh.url, "IMBH");
        let alone = |route: &str, spans: Vec<Value>| {
            let imbh = FakeImbh::serving(spans);
            let text = text_stdout(&run(&with_output(&args(&imbh.url, &[route]), "text")));
            let body = text.split("\n\nnext\n").next().unwrap().to_owned();
            body.lines()
                .map(|line| {
                    if line.is_empty() {
                        String::new()
                    } else {
                        format!("  {line}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let want = format!(
            "REGRESSION  the 5xx rate of the candidate rose by more than the allowance on 1 of 2 routes

  status      difference  route
  REGRESSION  +8 pp       POST /cart
  PASS        0 pp        GET /checkout

route  POST /cart
{}

route  GET /checkout
{}

next
  revgate trace c0000000000000000000000000001007 --imbh-url IMBH
",
            alone(CART, cart_regression()),
            alone(ROUTE, checkout_pass()),
        );
        assert_eq!(text, want);
        assert_eq!(
            next_commands(&text),
            ["revgate trace c0000000000000000000000000001007 --imbh-url IMBH"]
        );
    }

    #[test]
    fn the_text_of_an_inconclusive_route_suggests_doctor_for_that_route() {
        let mut spans = checkout_pass();
        spans.extend(cart_short());
        let imbh = FakeImbh::serving(spans);

        let output = run(&with_output(
            &with(args(&imbh.url, &[ROUTE, CART]), "--timeout", "1s"),
            "text",
        ));

        assert_eq!(output.status.code(), Some(3));
        let text = text_stdout(&output);
        assert!(
            text.starts_with(
                "INCONCLUSIVE  fewer spans than expected on 1 of 2 routes\n\n  status        difference  route\n  INCONCLUSIVE  -           POST /cart\n  PASS          0 pp        GET /checkout\n"
            ),
            "{text}"
        );
        assert_eq!(
            next_commands(&text),
            [format!(
                "revgate doctor --namespace demo --deployment checkout --run-id smoke-42 --route 'POST /cart' --imbh-url {}",
                imbh.url
            )]
        );
    }
}

fn timed(revision: &str, durations: impl Fn(usize) -> (u16, u64)) -> Vec<Value> {
    (0..100)
        .map(|i| {
            let (status, duration_ns) = durations(i);
            let mut row = row(revision, i, json!(status));
            row["duration_ns"] = json!(duration_ns);
            row
        })
        .collect()
}

fn latency_run(
    baseline: Vec<Value>,
    candidate: Vec<Value>,
    max_delta_pp: &str,
) -> (Output, FakeImbh) {
    let imbh = FakeImbh::serving(baseline.into_iter().chain(candidate).collect());
    let mut args = with(base_args(Some(&imbh.url)), "--max-delta-pp", max_delta_pp);
    args.extend(["--max-p95-increase-pct".to_owned(), "20".to_owned()]);
    (run_with_env(&args, &[]), imbh)
}

#[test]
fn a_p95_that_rose_by_exactly_the_limit_passes_and_one_nanosecond_more_is_a_regression() {
    let baseline = || timed(BASELINE, |i| (200, (i as u64 + 1) * 1_000_000));
    let at_limit = timed(CANDIDATE, |i| (200, (i as u64 + 1) * 1_200_000));
    let (output, imbh) = latency_run(baseline(), at_limit, "5");
    assert_eq!(output.status.code(), Some(0));
    assert!(
        imbh.first_sql().contains("duration_ns"),
        "{}",
        imbh.first_sql()
    );
    let report = json_stdout(&output);
    assert_eq!(report["status"], "pass");
    assert_eq!(report["max_p95_increase_pct"], json!(20.0));
    assert_eq!(
        report["latency"],
        json!({
            "status": "pass",
            "baseline_p95_ns": 95_000_000u64,
            "candidate_p95_ns": 114_000_000u64,
            "increase_pct": 20.0,
        })
    );
    assert_eq!(report["regressions"], json!([]));

    let above = timed(CANDIDATE, |i| (200, (i as u64 + 1) * 1_200_000 + 1));
    let (output, _) = latency_run(baseline(), above, "5");
    assert_eq!(output.status.code(), Some(1));
    let report = json_stdout(&output);
    assert_eq!(report["status"], "regression");
    assert_eq!(report["latency"]["status"], "regression");
    assert_eq!(report["latency"]["candidate_p95_ns"], json!(114_000_001u64));
    assert_eq!(report["regressions"], json!(["p95_latency"]));
}

#[test]
fn the_p95_leaves_out_the_spans_with_a_5xx() {
    let baseline = timed(BASELINE, |_| (200, 100_000_000));
    let candidate = timed(CANDIDATE, |i| {
        if i >= 90 {
            (503, 60_000_000_000)
        } else {
            (200, 100_000_000)
        }
    });
    let (output, _) = latency_run(baseline, candidate, "20");
    assert_eq!(output.status.code(), Some(0));
    let report = json_stdout(&output);
    assert_eq!(report["latency"]["candidate_p95_ns"], json!(100_000_000u64));
    assert_eq!(report["regressions"], json!([]));
}

#[test]
fn a_candidate_whose_every_request_failed_has_no_p95_and_the_rate_still_decides() {
    let baseline = timed(BASELINE, |_| (200, 100_000_000));
    let candidate = timed(CANDIDATE, |_| (500, 100_000_000));
    let (output, _) = latency_run(baseline, candidate, "5");
    assert_eq!(output.status.code(), Some(1));
    let report = json_stdout(&output);
    assert_eq!(report["status"], "regression");
    assert_eq!(
        report["latency"],
        json!({
            "status": "inconclusive",
            "reason": "no_spans_without_5xx",
            "baseline_p95_ns": 100_000_000u64,
            "candidate_p95_ns": null,
            "increase_pct": null,
        })
    );
    assert_eq!(report["regressions"], json!(["http_5xx_rate"]));

    let all_failed_but_allowed = timed(CANDIDATE, |_| (500, 100_000_000));
    let (output, _) = latency_run(
        timed(BASELINE, |_| (200, 100_000_000)),
        all_failed_but_allowed,
        "100",
    );
    assert_eq!(output.status.code(), Some(3));
    let report = json_stdout(&output);
    assert_eq!(report["status"], "inconclusive");
    assert_eq!(report["regressions"], json!([]));
}

fn without_revisions(url: &str) -> Vec<String> {
    let mut args = base_args(Some(url));
    for flag in ["--baseline", "--candidate"] {
        let at = args.iter().position(|a| a == flag).unwrap();
        args.drain(at..at + 2);
    }
    args
}

#[test]
fn baseline_and_candidate_are_required_without_the_cluster_mode_with_a_tip() {
    let imbh = FakeImbh::serving(Vec::new());
    let mut one = without_revisions(&imbh.url);
    one.extend(["--candidate".to_owned(), CANDIDATE.to_owned()]);
    for (args, needle) in [
        (
            without_revisions(&imbh.url),
            "--baseline and --candidate are required without --cluster:\n  --baseline <BASELINE>\n  --candidate <CANDIDATE>\n\ntip: `revgate revisions",
        ),
        (one, "--baseline and --candidate go together"),
    ] {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(needle), "{stderr}");
    }
    assert_eq!(imbh.request_count(), 0);
}

#[cfg(not(feature = "kubernetes"))]
#[test]
fn without_kubernetes_support_compare_in_the_cluster_mode_is_an_argument_error() {
    let imbh = FakeImbh::serving(Vec::new());
    let mut args = without_revisions(&imbh.url);
    args.push("--cluster".to_owned());
    for (args, vars) in [
        (args, vec![]),
        (without_revisions(&imbh.url), vec![("REVGATE_CLUSTER", "1")]),
    ] {
        let output = run_with_env(&args, &vars);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("no Kubernetes support"), "{stderr}");
    }
    assert_eq!(imbh.request_count(), 0);
}

#[cfg(not(feature = "kubernetes"))]
#[test]
fn without_kubernetes_support_gate_is_an_argument_error_before_any_request() {
    let imbh = FakeImbh::serving(Vec::new());
    let app = FakeImbh::start(|_| (200, "{}".to_owned()));
    let args: Vec<String> = [
        "gate",
        "--imbh-url",
        &imbh.url,
        "--namespace",
        "demo",
        "--deployment",
        "checkout",
        "--route",
        "GET /checkout",
        "--url",
        &app.url,
        "--count",
        "5",
        "--run-id",
        "smoke-42",
        "--expected-per-revision",
        "5",
    ]
    .map(String::from)
    .to_vec();
    let output = run_with_env(&args, &[]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("revgate gate needs the Kubernetes mode: this build of revgate has no Kubernetes support"),
        "{stderr}"
    );
    assert_eq!(imbh.request_count(), 0);
    assert_eq!(app.request_count(), 0);
}

mod metrics {
    use super::*;

    fn stderr(output: &Output) -> String {
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    fn sampled_spans() -> Vec<Value> {
        let mut spans: Vec<Value> = (0..100)
            .filter(|i| i % 10 == 0)
            .map(|i| row(BASELINE, i, json!(200.0)))
            .collect();
        spans.extend(
            (0..100)
                .filter(|i| *i < 10 || i % 10 == 0)
                .map(|i| row(CANDIDATE, i, json!(if i < 10 { 500.0 } else { 200.0 }))),
        );
        spans
    }

    fn count(revision: &str, status: f64, requests: Value, settled: u8) -> Value {
        json!({
            "route": ROUTE, "revision": revision, "http_status": status,
            "requests": requests, "settled": settled,
        })
    }

    fn counts(settled: u8) -> Vec<Value> {
        vec![
            count(BASELINE, 200.0, json!("100"), settled),
            count(BASELINE, 500.0, json!("0"), settled),
            count(CANDIDATE, 200.0, json!("90"), settled),
            count(CANDIDATE, 500.0, json!("10"), settled),
        ]
    }

    fn store(answers: Vec<Vec<Value>>) -> FakeImbh {
        let bodies: Vec<String> = answers
            .into_iter()
            .map(|rows| Value::Array(rows).to_string())
            .collect();
        FakeImbh::start(move |index| (200, bodies[index % bodies.len()].clone()))
    }

    fn metrics_args(url: &str) -> Vec<String> {
        let mut args = base_args(Some(url));
        args.extend(["--rate-from".to_owned(), "metrics".to_owned()]);
        args
    }

    #[test]
    fn the_metrics_count_the_requests_and_the_sampled_spans_give_the_evidence() {
        let imbh = store(vec![sampled_spans(), counts(1)]);

        let output = run(&metrics_args(&imbh.url));

        assert_eq!(output.status.code(), Some(1), "stderr: {}", stderr(&output));
        let report = json_stdout(&output);
        assert_eq!(report["status"], "regression");
        assert_eq!(report["rate_from"], "metrics");
        assert_eq!(report["baseline"], tally(BASELINE, 100, 0));
        assert_eq!(report["candidate"], tally(CANDIDATE, 100, 10));
        assert_eq!(report["delta_pp"], 10.0);
        let evidence: BTreeSet<String> = report["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["trace_id"].as_str().unwrap().to_owned())
            .collect();
        let failing: BTreeSet<String> = (0..10).map(|i| trace_id(CANDIDATE, i)).collect();
        assert!(
            evidence.is_subset(&failing) && !evidence.is_empty(),
            "{evidence:?}"
        );
        let requests = imbh.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(!requests[0].body.contains("metrics_histogram"));
        assert!(requests[1].body.contains("metrics_histogram"));
    }

    #[test]
    fn the_spans_alone_are_too_few_to_judge_the_same_run() {
        let imbh = store(vec![sampled_spans()]);

        let output = run(&with(base_args(Some(&imbh.url)), "--timeout", "1s"));

        assert_eq!(output.status.code(), Some(3), "stderr: {}", stderr(&output));
        let report = json_stdout(&output);
        assert_eq!(report["baseline"], tally(BASELINE, 10, 0));
        assert_eq!(report["candidate"], tally(CANDIDATE, 19, 10));
        assert!(report.get("rate_from").is_none());
        assert!(
            imbh.requests
                .lock()
                .unwrap()
                .iter()
                .all(|r| !r.body.contains("metrics_histogram"))
        );
    }

    #[test]
    fn tagged_unsettled_counts_never_pass() {
        for ceiling in [false, true] {
            let imbh = store(vec![sampled_spans(), counts(0)]);
            let mut args = with(
                with(
                    with(metrics_args(&imbh.url), "--timeout", "2s"),
                    "--poll-interval",
                    "3s",
                ),
                "--max-delta-pp",
                "20",
            );
            if ceiling {
                args.extend(["--max-5xx-pct", "20"].map(String::from));
            }
            let output = run(&args);
            assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
            let report = json_stdout(&output);
            assert_eq!(report["metrics_settled"], false);
            assert!(report["delta_pp"].is_number());
        }
    }

    #[test]
    fn counts_that_have_not_reached_the_end_of_the_run_are_polled_again() {
        let imbh = store(vec![sampled_spans(), counts(0), sampled_spans(), counts(1)]);

        let output = run(&metrics_args(&imbh.url));

        assert_eq!(output.status.code(), Some(1), "stderr: {}", stderr(&output));
        assert_eq!(imbh.request_count(), 4);
        assert!(
            stderr(&output)
                .contains("revgate: query 1: the metrics have not reached the end of the run yet"),
            "{}",
            stderr(&output)
        );
    }

    #[test]
    fn counts_that_never_settle_are_judged_at_the_timeout() {
        let imbh = store(vec![sampled_spans(), counts(0)]);

        let output = run(&with(metrics_args(&imbh.url), "--timeout", "1s"));

        assert_eq!(output.status.code(), Some(1), "stderr: {}", stderr(&output));
        assert!(imbh.request_count() > 2);
    }

    #[test]
    fn overflowing_metrics_are_query_failures_on_either_revision() {
        for side in [BASELINE, CANDIDATE] {
            let imbh = store(vec![
                vec![],
                vec![
                    count(side, 500.0, json!(u64::MAX.to_string()), 1),
                    count(side, 503.0, json!(1), 1),
                    count(BASELINE, 200.0, json!(100), 1),
                    count(CANDIDATE, 200.0, json!(100), 1),
                ],
            ]);
            let output = run(&metrics_args(&imbh.url));
            assert_eq!(output.status.code(), Some(4), "{}", stderr(&output));
            let report = json_stdout(&output);
            assert_eq!(report["status"], "query_failed");
            assert!(report["error"].as_str().unwrap().contains("overflow"));
            assert_eq!(imbh.request_count(), 2);
        }
    }

    #[test]
    fn a_count_that_cannot_be_parsed_is_query_failed() {
        let imbh = store(vec![
            sampled_spans(),
            vec![count(BASELINE, 200.0, json!("-1"), 1)],
        ]);

        let output = run(&metrics_args(&imbh.url));

        assert_eq!(output.status.code(), Some(4), "stderr: {}", stderr(&output));
        assert_eq!(
            json_stdout(&output)["error"],
            "IMBH row 0: requests is not a whole number at or above 0"
        );
    }

    #[test]
    fn the_metrics_need_imbhd() {
        for store in ["clickhouse", "tempo"] {
            let mut args = metrics_args("http://127.0.0.1:9");
            args.extend(["--store".to_owned(), store.to_owned()]);

            let output = run(&args);

            assert_eq!(output.status.code(), Some(2), "{store}");
            assert!(
                stderr(&output).contains("--rate-from metrics needs --store imbh"),
                "{}",
                stderr(&output)
            );
        }
    }

    #[test]
    fn a_report_of_several_routes_says_that_the_metrics_counted_the_requests() {
        let mut spans = sampled_spans();
        spans.extend(sampled_spans().into_iter().map(|mut span| {
            span["route"] = json!("GET /cart");
            span["span_id"] = json!(format!("F{}", &span["span_id"].as_str().unwrap()[1..]));
            span
        }));
        let mut counted = counts(1);
        counted.extend(counts(1).into_iter().map(|mut count| {
            count["route"] = json!("GET /cart");
            count
        }));
        let imbh = store(vec![spans, counted]);
        let mut args = metrics_args(&imbh.url);
        args.extend(["--route".to_owned(), "GET /cart".to_owned()]);

        let json = run(&args);
        let text = run(&with(args, "--output", "text"));

        assert_eq!(json.status.code(), Some(1), "stderr: {}", stderr(&json));
        let report = json_stdout(&json);
        assert_eq!(report["rate_from"], "metrics");
        assert_eq!(report["routes"][1]["candidate"], tally(CANDIDATE, 100, 10));
        let text = String::from_utf8(text.stdout).unwrap();
        assert_eq!(
            text.lines()
                .filter(|line| line.trim_start().starts_with("rate from"))
                .count(),
            1,
            "{text}"
        );
    }

    #[test]
    fn the_text_says_that_the_metrics_counted_the_requests() {
        let imbh = store(vec![sampled_spans(), counts(1)]);

        let output = run(&with(metrics_args(&imbh.url), "--output", "text"));

        assert_eq!(output.status.code(), Some(1));
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.lines()
                .any(|line| line.trim_start().starts_with("rate from")
                    && line.contains("HTTP request metrics")),
            "{text}"
        );
    }
}

mod live {
    use super::*;

    const UNTIL: &str = "2026-12-05T01:10:00+09:00";
    const START_NS: &str = "1796400000000000000";
    const END_NS: &str = "1796400600000000000";

    fn stderr(output: &Output) -> String {
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    fn failed_spans() -> Vec<Value> {
        (0..10).map(|i| row(CANDIDATE, i, json!(500.0))).collect()
    }

    fn count(revision: &str, status: f64, requests: &str, settled: u8) -> Value {
        json!({
            "route": ROUTE, "revision": revision, "http_status": status,
            "requests": requests, "settled": settled,
        })
    }

    fn counts(settled: u8) -> Vec<Value> {
        vec![
            count(BASELINE, 200.0, "1000", settled),
            count(BASELINE, 500.0, "2", settled),
            count(CANDIDATE, 200.0, "970", settled),
            count(CANDIDATE, 503.0, "30", settled),
        ]
    }

    fn store(answers: Vec<Vec<Value>>) -> FakeImbh {
        let bodies: Vec<String> = answers
            .into_iter()
            .map(|rows| Value::Array(rows).to_string())
            .collect();
        FakeImbh::start(move |index| (200, bodies[index % bodies.len()].clone()))
    }

    fn without_run_id(mut args: Vec<String>) -> Vec<String> {
        let at = args.iter().position(|a| a == "--run-id").unwrap();
        args.drain(at..at + 2);
        args
    }

    fn live_args(url: &str) -> Vec<String> {
        let mut args = with(
            with(without_run_id(base_args(Some(url))), "--max-delta-pp", "1"),
            "--expected-per-revision",
            "500",
        );
        args.extend(["--live", "10m", "--until", UNTIL].map(str::to_owned));
        args
    }

    #[test]
    fn imbh_rejects_either_pod_set_without_an_aligned_source() {
        let server = FakeImbh::serving(vec![]);
        for flag in ["--baseline-pods", "--candidate-pods"] {
            let mut args = live_args(&server.url);
            args.extend([flag, "a"].map(String::from));
            refused(&args, "need an aligned metrics source");
        }
        assert_eq!(server.request_count(), 0);
    }

    #[test]
    fn live_ceiling_is_independent_of_delta() {
        let imbh = store(vec![failed_spans(), counts(1)]);
        let mut args = with(live_args(&imbh.url), "--max-delta-pp", "5");
        args.extend(["--max-5xx-pct", "2"].map(String::from));
        let output = run(&args);
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(json_stdout(&output)["policy"]["relative"], "pass");
    }

    #[test]
    fn live_traffic_is_judged_from_the_metrics_of_the_window_without_a_run_id() {
        let imbh = store(vec![failed_spans(), counts(1)]);

        let output = run(&live_args(&imbh.url));

        assert_eq!(output.status.code(), Some(1), "stderr: {}", stderr(&output));
        let report = json_stdout(&output);
        assert_eq!(report["status"], "regression");
        assert_eq!(report["rate_from"], "metrics");
        assert_eq!(report["expected_per_revision"], 500);
        assert_eq!(
            report["live"],
            json!({
                "start": "2026-12-04T16:00:00.000000000Z",
                "end": "2026-12-04T16:10:00.000000000Z",
            })
        );
        assert_eq!(report["baseline"], tally(BASELINE, 1002, 2));
        assert_eq!(report["candidate"], tally(CANDIDATE, 1000, 30));
        assert_eq!(report["evidence"].as_array().unwrap().len(), 3);
        let requests = imbh.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        for request in requests.iter() {
            assert!(!request.body.contains("revgate.run_id"), "{}", request.body);
        }
        assert!(requests[0].body.contains("BETWEEN 500 AND 599"));
        assert!(requests[0].body.contains(&format!(">= {START_NS}")));
        assert!(requests[0].body.contains(&format!("< {END_NS}")));
        assert!(requests[1].body.contains("metrics_histogram"));
        assert!(
            requests[1]
                .body
                .contains(&format!("arrow_cast({START_NS}, 'Int64') AS window_start"))
        );
        assert!(
            requests[1]
                .body
                .contains(&format!("arrow_cast({END_NS}, 'Int64') AS window_end"))
        );
    }

    #[test]
    fn too_few_requests_in_the_window_are_inconclusive_without_waiting() {
        let imbh = store(vec![failed_spans(), counts(1)]);

        let output = run(&with(
            live_args(&imbh.url),
            "--expected-per-revision",
            "1001",
        ));

        assert_eq!(output.status.code(), Some(3), "stderr: {}", stderr(&output));
        let report = json_stdout(&output);
        assert_eq!(report["reason"], "insufficient_spans");
        assert_eq!(report["candidate"], tally(CANDIDATE, 1000, 30));
        assert_eq!(imbh.request_count(), 2);
    }

    #[test]
    fn mutation_unsettled_is_scoped_to_the_incomplete_route() {
        for multiple in [false, true] {
            for format in ["json", "text"] {
                let mut rows = counts(0);
                if multiple {
                    rows.extend(counts(1).into_iter().map(|mut row| {
                        row["route"] = json!("POST /cart");
                        row
                    }));
                }
                let imbh = store(vec![vec![], rows]);
                let mut args = with(
                    with(
                        with(live_args(&imbh.url), "--poll-interval", "11s"),
                        "--max-delta-pp",
                        "20",
                    ),
                    "--output",
                    format,
                );
                if multiple {
                    args.extend(["--route", "POST /cart"].map(String::from));
                }
                let out = run(&args);
                assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
                if format == "text" {
                    let text = common::text_stdout(&out);
                    assert!(
                        text.contains(if multiple {
                            "some metric windows are incomplete"
                        } else {
                            "metrics did not reach the end of the window"
                        }),
                        "{text}"
                    );
                } else if multiple {
                    let report = json_stdout(&out);
                    assert_eq!(report["routes"][0]["metrics_settled"], false);
                    assert_eq!(report["routes"][0]["status"], "inconclusive");
                    assert_eq!(report["routes"][1]["status"], "pass");
                    assert!(report["routes"][1].get("metrics_settled").is_none());
                }
            }
        }
    }

    #[test]
    fn live_metrics_accept_the_maximum_and_reject_one_more_success() {
        for (last, code) in [("1", 0), ("2", 4)] {
            let imbh = store(vec![
                vec![],
                vec![
                    count(BASELINE, 200.0, "1000", 1),
                    count(CANDIDATE, 200.0, &(u64::MAX - 1).to_string(), 1),
                    count(CANDIDATE, 201.0, last, 1),
                ],
            ]);
            let output = run(&live_args(&imbh.url));
            assert_eq!(output.status.code(), Some(code), "{}", stderr(&output));
            let report = json_stdout(&output);
            if code == 0 {
                assert_eq!(report["candidate"]["observed"], u64::MAX);
            } else {
                assert_eq!(report["status"], "query_failed");
            }
        }
    }

    #[test]
    fn live_unsettled_counts_never_pass() {
        for ceiling in [false, true] {
            let imbh = store(vec![failed_spans(), counts(0)]);
            let mut args = with(
                with(
                    with(live_args(&imbh.url), "--timeout", "2s"),
                    "--poll-interval",
                    "3s",
                ),
                "--max-delta-pp",
                "20",
            );
            if ceiling {
                args.extend(["--max-5xx-pct", "20"].map(String::from));
            }
            let output = run(&args);
            assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
            let report = json_stdout(&output);
            assert_eq!(report["metrics_settled"], false);
            assert!(report["delta_pp"].is_number());
        }
    }

    #[test]
    fn counts_that_have_not_reached_the_end_of_the_window_are_polled_again() {
        let imbh = store(vec![failed_spans(), counts(0), failed_spans(), counts(1)]);

        let output = run(&live_args(&imbh.url));

        assert_eq!(output.status.code(), Some(1), "stderr: {}", stderr(&output));
        assert_eq!(imbh.request_count(), 4);
        assert!(
            stderr(&output).contains(
                "revgate: query 1: the metrics have not reached the end of the window yet"
            ),
            "{}",
            stderr(&output)
        );
    }

    #[test]
    fn without_until_the_window_ends_when_the_command_starts() {
        let imbh = store(vec![vec![], counts(1)]);
        let mut args = live_args(&imbh.url);
        let at = args.iter().position(|a| a == "--until").unwrap();
        args.drain(at..at + 2);
        let nanos = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        };

        let before = nanos();
        let output = run(&args);
        let after = nanos();

        assert_eq!(output.status.code(), Some(1), "stderr: {}", stderr(&output));
        let requests = imbh.requests.lock().unwrap();
        let number = |marker: &str| -> u128 {
            let (head, _) = requests[1].body.split_once(marker).unwrap();
            let (_, digits) = head.rsplit_once("arrow_cast(").unwrap();
            digits.split_once(',').unwrap().0.parse().unwrap()
        };
        let (start, end) = (number(" AS window_start"), number(" AS window_end"));
        assert!((before..=after).contains(&end), "{before} {end} {after}");
        assert_eq!(end - start, 600_000_000_000);
        assert_eq!(json_stdout(&output)["evidence"], json!([]));
    }

    #[test]
    fn the_text_names_the_window_and_counts_requests() {
        let imbh = store(vec![failed_spans(), counts(1)]);

        let output = run(&with(live_args(&imbh.url), "--output", "text"));

        assert_eq!(output.status.code(), Some(1));
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.lines()
                .any(|line| line.split_whitespace().collect::<Vec<_>>()
                    == [
                        "window",
                        "2026-12-04T16:00:00.000000000Z",
                        "to",
                        "2026-12-04T16:10:00.000000000Z"
                    ]),
            "{text}"
        );
        assert!(text.contains("500 requests per revision"), "{text}");
        assert!(text.contains("rate from"), "{text}");
    }

    fn refused(args: &[String], message: &str) {
        let output = run(args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?} {}",
            stderr(&output)
        );
        assert!(output.stdout.is_empty());
        assert!(
            stderr(&output).contains(message),
            "{message}: {}",
            stderr(&output)
        );
    }

    #[test]
    fn imbh_live_rejects_replica_and_deadline_options_before_querying() {
        let imbh = FakeImbh::serving(vec![]);
        for flags in [
            vec!["--baseline-pods", "a"],
            vec!["--candidate-pods", "b"],
            vec!["--deadline-ms", "2000", "--min-within-pct", "99"],
        ] {
            let mut args = live_args(&imbh.url);
            args.extend(flags.into_iter().map(String::from));
            refused(
                &args,
                "pod sets and deadlines need an aligned metrics source",
            );
        }
        for (flag, value, required) in [
            ("--deadline-ms", "2000", "--min-within-pct"),
            ("--min-within-pct", "99", "--deadline-ms"),
        ] {
            let mut args = live_args(&imbh.url);
            args.extend([flag, value].map(String::from));
            refused(&args, required);
        }
        assert_eq!(imbh.request_count(), 0);
    }

    #[test]
    fn a_run_id_and_a_live_window_exclude_each_other() {
        let url = "http://127.0.0.1:9";
        let mut both = live_args(url);
        both.extend(["--run-id".to_owned(), "smoke-42".to_owned()]);
        refused(&both, "cannot be used with");
        let mut neither = without_run_id(base_args(Some(url)));
        neither.retain(|a| a != "--live");
        refused(&neither, "--run-id");
        let mut until = base_args(Some(url));
        until.extend(["--until".to_owned(), UNTIL.to_owned()]);
        refused(&until, "--live");
    }

    #[test]
    fn a_report_of_several_routes_holds_the_window_once() {
        let mut spans = failed_spans();
        spans.extend(failed_spans().into_iter().map(|mut span| {
            span["route"] = json!("GET /cart");
            span["span_id"] = json!(format!("F{}", &span["span_id"].as_str().unwrap()[1..]));
            span
        }));
        let mut counted = counts(1);
        counted.extend(counts(1).into_iter().map(|mut count| {
            count["route"] = json!("GET /cart");
            count
        }));
        let imbh = store(vec![spans, counted]);
        let mut args = live_args(&imbh.url);
        args.extend(["--route".to_owned(), "GET /cart".to_owned()]);

        let json = run(&args);
        let text = run(&with(args, "--output", "text"));

        assert_eq!(json.status.code(), Some(1), "stderr: {}", stderr(&json));
        let report = json_stdout(&json);
        assert_eq!(report["live"]["end"], "2026-12-04T16:10:00.000000000Z");
        assert_eq!(report["routes"][1]["candidate"], tally(CANDIDATE, 1000, 30));
        let text = String::from_utf8(text.stdout).unwrap();
        assert_eq!(
            text.lines()
                .filter(|line| line.trim_start().starts_with("window"))
                .count(),
            1,
            "{text}"
        );
    }

    #[test]
    fn a_window_outside_its_limits_is_refused() {
        let url = "http://127.0.0.1:9";
        refused(&with(live_args(url), "--live", "0s"), "greater than zero");
        refused(&with(live_args(url), "--live", "999ms"), "at least 1s");
        refused(&with(live_args(url), "--live", "25h"), "at most 24h");
        refused(
            &with(live_args(url), "--until", "2026-12-05T01:10:00"),
            "RFC 3339",
        );
        refused(
            &with(live_args(url), "--until", "2200-01-01T00:00:00Z"),
            "--until is in the future",
        );
        refused(
            &with(live_args(url), "--until", "1677-09-21T00:12:43.145224192Z"),
            "the window starts before 1677",
        );
    }

    #[test]
    fn live_traffic_judges_no_latency_and_reads_only_imbhd() {
        let url = "http://127.0.0.1:9";
        let mut latency = live_args(url);
        latency.extend(["--max-p95-increase-pct".to_owned(), "20".to_owned()]);
        refused(&latency, "cannot be used with");
        for store in ["clickhouse", "tempo"] {
            let mut args = live_args(url);
            args.extend(["--store".to_owned(), store.to_owned()]);
            refused(&args, "--live needs --store imbh");
        }
    }
}

#[test]
fn ceiling_blocks_equal_unhealthy_revisions() {
    let mut spans = rows(BASELINE, 100, |i| i < 2);
    spans.extend(rows(CANDIDATE, 100, |i| i < 2));
    let imbh = FakeImbh::serving(spans);
    let mut args = base_args(Some(&imbh.url));
    assert_eq!(run(&args).status.code(), Some(0));
    args.extend(["--max-5xx-pct", "0.1", "--ceiling-scope", "both"].map(String::from));
    let output = run(&args);
    assert_eq!(output.status.code(), Some(1));
    let report = json_stdout(&output);
    assert_eq!(report["policy"]["relative"], "pass");
    assert_eq!(report["policy"]["baseline"], "unhealthy_baseline");
    assert_eq!(report["policy"]["candidate"], "above_ceiling");
    let text = run(&with(args, "--output", "text"));
    assert!(
        String::from_utf8(text.stdout)
            .unwrap()
            .contains("unhealthy_baseline")
    );
}

#[test]
fn strict_decisions_repeat_and_never_hide_a_regression() {
    for (failures, margin, code, reason) in [
        (0, "5", 3, "unresolved"),
        (0, "20", 0, "supported"),
        (8, "5", 1, "observed_breach"),
    ] {
        let mut spans = rows(BASELINE, 100, |_| false);
        spans.extend(rows(CANDIDATE, 100, |i| i < failures));
        let imbh = FakeImbh::serving(spans);
        let mut args = with(base_args(Some(&imbh.url)), "--max-delta-pp", margin);
        args.push("--strict".into());
        let output = run(&args);
        assert_eq!(output.status.code(), Some(code));
        let report = json_stdout(&output);
        assert_eq!(report["policy"]["confidence"]["reason"], reason);
        assert_eq!(report, json_stdout(&run(&args)));
        args.extend(["--route", "GET /missing"].map(String::from));
        let mixed = run(&with(args, "--timeout", "500ms"));
        assert_eq!(mixed.status.code(), Some(if code == 1 { 1 } else { 3 }));
        assert_eq!(
            json_stdout(&mixed)["routes"][1]["policy"]["confidence"]["reason"],
            "insufficient"
        );
    }
}

fn percentile_run(count: usize, baseline: u64, candidate: u64, flags: &[&str]) -> Output {
    let mut spans = Vec::new();
    for (revision, tail) in [(BASELINE, baseline), (CANDIDATE, candidate)] {
        for i in 0..count {
            let mut span = row(revision, i, json!(200));
            span["duration_ns"] = json!(if i < count * 96 / 100 {
                tail.min(100_000_000)
            } else {
                tail
            });
            spans.push(span);
        }
    }
    let imbh = FakeImbh::serving(spans);
    let mut args = with(
        base_args(Some(&imbh.url)),
        "--expected-per-revision",
        &count.to_string(),
    );
    args.extend(flags.iter().map(|s| s.to_string()));
    run_with_env(&args, &[])
}

#[test]
fn tagged_percentiles_keep_separate_verdicts() {
    let flags = [
        "--max-p95-increase-pct",
        "10",
        "--max-p99-increase-pct",
        "20",
    ];
    let out = percentile_run(400, 300_000_000, 450_000_000, &flags);
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = json_stdout(&out);
    let checks = &report["policy"]["percentiles"];
    assert_eq!(checks[0]["status"], "pass");
    assert_eq!(checks[1]["status"], "regression");
    assert_eq!(checks[1]["increase_pct"], 50.0);
    assert_eq!(checks[1]["baseline_ns"], 300_000_000);
    assert_eq!(checks[1]["candidate_ns"], 450_000_000);
    assert_eq!(checks[1]["candidate_count"], 400);
    assert_eq!(checks[1]["required"], true);
}

#[test]
fn tagged_percentiles_compare_exactly_and_hold_below_the_floor() {
    for (n, b, c, code) in [
        (368, 100_000_000, 110_000_000, 0),
        (368, 100_000_000, 110_000_001, 1),
        (367, 100, 100, 3),
        (368, 0, 0, 0),
        (368, 0, 1, 1),
    ] {
        let out = percentile_run(n, b, c, &["--max-p99-increase-pct", "10"]);
        assert_eq!(out.status.code(), Some(code));
        let check = &json_stdout(&out)["policy"]["percentiles"][0];
        assert_eq!(check["percentile"], 99);
        if b == 0 {
            assert!(check["increase_pct"].is_null());
        }
        if n < 368 {
            assert_eq!(check["reason"], "insufficient_samples");
        }
    }
}

#[test]
fn tagged_percentiles_advisory_regression_does_not_block() {
    let out = percentile_run(400, 300, 450, &["--report-p99-increase-pct", "20"]);
    assert_eq!(out.status.code(), Some(0));
    let check = &json_stdout(&out)["policy"]["percentiles"][0];
    assert_eq!(check["required"], false);
    assert_eq!(check["status"], "regression");
}

#[test]
fn tagged_percentiles_require_complete_population_on_each_route() {
    let mut spans = Vec::new();
    for revision in [BASELINE, CANDIDATE] {
        for (offset, route) in [(0, ROUTE), (1000, "POST /cart")] {
            for i in 0..100 {
                let mut span = row(revision, i + offset, json!(if i < 28 { 500 } else { 200 }));
                span["route"] = json!(route);
                span["duration_ns"] = json!(if i < 28 {
                    9000
                } else if revision == CANDIDATE && offset > 0 {
                    111
                } else {
                    100
                });
                spans.push(span);
            }
        }
    }
    let run = |rows, output: &str| {
        let imbh = FakeImbh::serving(rows);
        let mut args = with(base_args(Some(&imbh.url)), "--output", output);
        args.extend(
            [
                "--route",
                "POST /cart",
                "--require-p95-increase-pct",
                "10",
                "--report-p99-increase-pct",
                "15",
            ]
            .map(str::to_owned),
        );
        run_with_env(&args, &[])
    };
    let out = run(spans.clone(), "json");
    assert_eq!(out.status.code(), Some(1));
    let report = json_stdout(&out);
    let routes = &report["routes"];
    assert_eq!(routes[0]["status"], "pass");
    assert_eq!(routes[1]["status"], "regression");
    assert_eq!(routes[1]["policy"]["percentiles"][0]["candidate_count"], 72);
    assert_eq!(
        routes[1]["policy"]["percentiles"][0]["reason"],
        "above_limit"
    );
    assert_eq!(
        routes[0]["policy"]["percentiles"][1]["status"],
        "inconclusive"
    );
    let text = String::from_utf8(run(spans.clone(), "text").stdout).unwrap();
    assert!(
        text.contains("p95 required") && text.contains("p99 report only"),
        "{text}"
    );
    let mut extra = row(CANDIDATE, 9000, json!(200));
    extra["duration_ns"] = json!(100);
    spans.push(extra);
    let report = json_stdout(&run(spans, "json"));
    assert_eq!(report["routes"][0]["status"], "inconclusive");
    assert_eq!(
        report["routes"][0]["policy"]["percentiles"][0]["reason"],
        "incomplete_population"
    );
}

#[test]
fn tagged_percentiles_reject_conflicting_modes_before_queries() {
    for flags in [
        [
            "--report-p99-increase-pct",
            "10",
            "--max-p99-increase-pct",
            "20",
        ],
        [
            "--report-p95-increase-pct",
            "10",
            "--require-p95-increase-pct",
            "20",
        ],
        ["--report-p95-increase-pct", "10", "--rate-from", "metrics"],
    ] {
        let mut args = base_args(Some("http://127.0.0.1:1"));
        args.extend(flags.map(str::to_owned));
        let out = run_with_env(&args, &[]);
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn tagged_percentiles_p95_can_be_selected_alone_in_either_mode() {
    for (flag, code) in [
        ("--require-p95-increase-pct", 1),
        ("--report-p95-increase-pct", 0),
    ] {
        let out = percentile_run(100, 100, 120, &[flag, "10"]);
        assert_eq!(out.status.code(), Some(code));
        assert_eq!(
            json_stdout(&out)["policy"]["percentiles"][0]["status"],
            "regression"
        );
    }
    let out = percentile_run(100, 120, 100, &["--require-p95-increase-pct", "0"]);
    let check = &json_stdout(&out)["policy"]["percentiles"][0];
    assert_eq!(check["reason"], "within_limit");
    assert!(check["increase_pct"].as_f64().unwrap() < 0.0);
}

#[test]
fn mutation_partial_http_cannot_approve_complete_looking_spans() {
    let mut spans = rows(BASELINE, 100, |_| false);
    spans.extend(rows(CANDIDATE, 100, |_| false));
    let data = Value::Array(spans).to_string();
    let server = FakeImbh::start(move |_| (206, data.clone()));
    let out = run(&base_args(Some(&server.url)));
    assert_eq!(out.status.code(), Some(4));
    assert_eq!(json_stdout(&out)["status"], "query_failed");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("trace_id"));
}

#[test]
fn probe_receipts_bind_each_observed_request_to_one_answer() {
    let dir = std::env::temp_dir().join(format!("revgate-probes-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("replies.json");
    let file = path.to_str().unwrap();
    let app = FakeImbh::responding("http", Ok, |i, _| {
        let revision = if i == 0 { BASELINE } else { CANDIDATE };
        (
            200,
            format!("x-revgate-revision: {revision}\r\n"),
            String::new(),
        )
    });
    let send = [
        "send",
        "--url",
        &app.url,
        "--count",
        "2",
        "--run-id",
        "smoke-42",
        "--probe-file",
        file,
    ]
    .map(String::from);
    let output = run(&send);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(run(&send).status.code(), Some(2));
    assert_eq!(app.request_count(), 2);
    let data: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut spans = vec![row(BASELINE, 1, json!(200)), row(CANDIDATE, 2, json!(200))];
    for (i, r) in app.requests.lock().unwrap().iter().enumerate() {
        let (_, parent) = r.headers.iter().find(|(k, _)| k == "traceparent").unwrap();
        spans[i]["trace_id"] = json!(&parent[3..35]);
    }
    let check = |rows: Vec<Value>, code| {
        let store = FakeImbh::serving(rows);
        let mut args = with(base_args(Some(&store.url)), "--expected-per-revision", "1");
        args.extend(["--probe-file", file].map(String::from));
        let output = run(&args);
        assert_eq!(output.status.code(), Some(code), "{output:?}");
    };
    check(spans.clone(), 0);
    for (key, val) in [
        ("trace_id", json!(trace_id(BASELINE, 9))),
        ("revision", json!(CANDIDATE)),
        ("http_status", json!(500)),
    ] {
        let mut wrong = spans.clone();
        wrong[0][key] = val;
        check(wrong, 3);
    }
    let mut extra = spans.clone();
    extra.push(row(BASELINE, 3, json!(200)));
    check(extra, 3);
    let mut repeated = spans.clone();
    repeated[1]["trace_id"] = spans[0]["trace_id"].clone();
    repeated[1]["revision"] = json!(BASELINE);
    check(repeated, 3);
    for (key, val) in [
        ("run_id", json!("other")),
        ("requested", json!(3)),
        ("answers", json!([data["answers"][0], data["answers"][0]])),
    ] {
        let mut wrong = data.clone();
        wrong[key] = val;
        std::fs::write(&path, wrong.to_string()).unwrap();
        check(spans.clone(), 4);
    }
    let mut unknown = data;
    unknown["answers"][0][1] = json!("unknown");
    std::fs::write(&path, unknown.to_string()).unwrap();
    check(spans, 3);
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
