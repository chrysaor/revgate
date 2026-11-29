#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use std::collections::BTreeSet;
use std::net::TcpListener;
use std::process::Output;
use std::thread;
use std::time::{Duration, Instant};

use common::{FakeImbh, run_with_env};
use revgate::report::{DOCTOR_SCHEMA, Status};
use serde_json::{Value, json};

fn trace_id(index: usize) -> String {
    format!("{index:032x}")
}

fn row(index: usize) -> Value {
    json!({
        "trace_id": trace_id(index).to_uppercase(),
        "span_id": format!("{index:016X}"),
        "name": "GET /checkout",
        "revision": "64b8d95f77",
        "has_run_id": 1,
        "http_status": 200.0,
    })
}

fn rows(count: usize) -> Vec<Value> {
    (0..count).map(row).collect()
}

fn base_args(url: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = [
        "doctor",
        "--namespace",
        "demo",
        "--deployment",
        "checkout",
        "--timeout",
        "10s",
    ]
    .map(String::from)
    .to_vec();
    if let Some(url) = url {
        args.extend(["--imbh-url".to_owned(), url.to_owned()]);
    }
    args
}

fn with(mut args: Vec<String>, flag: &str, value: &str) -> Vec<String> {
    match args.iter().position(|a| a == flag) {
        Some(at) => args[at + 1] = value.to_owned(),
        None => args.extend([flag.to_owned(), value.to_owned()]),
    }
    args
}

fn run(args: &[String]) -> Output {
    run_with_env(args, &[])
}

fn schema() -> Value {
    serde_json::from_str(DOCTOR_SCHEMA).unwrap()
}

fn json_stdout(output: &Output) -> Value {
    common::json_stdout(output, &schema())
}

fn found(spans: u64) -> Value {
    let result = if spans == 0 { "failed" } else { "ok" };
    json!({ "name": "spans_found", "result": result, "spans": spans })
}

fn default_attribute(name: &str) -> Option<&'static str> {
    match name {
        "revision_hash" => Some("k8s.pod.label.pod-template-hash"),
        "run_id" => Some("revgate.run_id"),
        "status_code" => Some("http.response.status_code"),
        _ => None,
    }
}

fn with_attribute(mut check: Value, name: &str) -> Value {
    if let Some(attribute) = default_attribute(name) {
        check["attribute"] = json!(attribute);
    }
    check
}

fn ok(name: &str) -> Value {
    with_attribute(
        json!({ "name": name, "result": "ok", "failing": 0, "trace_ids": [] }),
        name,
    )
}

fn failed(name: &str, failing: u64, traces: &[usize]) -> Value {
    let trace_ids: Vec<String> = traces.iter().map(|&i| trace_id(i)).collect();
    with_attribute(
        json!({ "name": name, "result": "failed", "failing": failing, "trace_ids": trace_ids }),
        name,
    )
}

fn report(status: &str, checks: Vec<Value>) -> Value {
    json!({ "schema_version": 1, "status": status, "truncated": false, "checks": checks })
}

fn doctor_with(spans: Vec<Value>, args: impl Fn(&str) -> Vec<String>) -> (Output, FakeImbh) {
    let imbh = FakeImbh::serving(spans);
    let output = run(&args(&imbh.url));
    (output, imbh)
}

#[test]
fn spans_with_every_value_pass_every_check_with_exit_0() {
    let (output, imbh) = doctor_with(rows(100), |url| {
        with(base_args(Some(url)), "--run-id", "smoke-42")
    });

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        json_stdout(&output),
        report(
            "ok",
            vec![
                found(100),
                ok("revision_hash"),
                ok("run_id"),
                ok("status_code"),
                ok("span_name"),
            ]
        )
    );
    assert_eq!(imbh.request_count(), 1);
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "revgate: 100 spans, every check passed\n"
    );
}

#[test]
fn spans_without_a_revision_hash_fail_that_check_alone_with_exit_1() {
    let mut spans = rows(100);
    for i in [70, 12, 55, 31, 90] {
        spans[i]["revision"] = json!(null);
    }
    spans[40]["revision"] = json!("not a hash");

    let (output, _imbh) = doctor_with(spans, |url| base_args(Some(url)));

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        json_stdout(&output),
        report(
            "checks_failed",
            vec![
                found(100),
                failed("revision_hash", 6, &[12, 31, 40]),
                ok("status_code"),
                ok("span_name"),
            ]
        )
    );
}

#[test]
fn spans_without_a_run_id_fail_the_run_id_check_only_when_a_run_is_named() {
    let mut spans = rows(10);
    spans[3]["has_run_id"] = json!(0);

    let (named, _imbh) = doctor_with(spans.clone(), |url| {
        with(base_args(Some(url)), "--run-id", "smoke-42")
    });
    let (unnamed, _imbh) = doctor_with(spans, |url| base_args(Some(url)));

    assert_eq!(named.status.code(), Some(1));
    assert_eq!(
        json_stdout(&named)["checks"],
        json!([
            found(10),
            ok("revision_hash"),
            failed("run_id", 1, &[3]),
            ok("status_code"),
            ok("span_name"),
        ])
    );
    assert_eq!(unnamed.status.code(), Some(0));
    assert_eq!(
        json_stdout(&unnamed)["checks"],
        json!([
            found(10),
            ok("revision_hash"),
            ok("status_code"),
            ok("span_name")
        ])
    );
}

#[test]
fn a_status_that_compare_rejects_fails_the_status_check() {
    let mut spans = rows(10);
    spans[1]["http_status"] = json!(null);
    spans[2]["http_status"] = json!(500.5);
    spans[3]["http_status"] = json!(700.0);
    spans[4].as_object_mut().unwrap().remove("http_status");
    spans[5]["http_status"] = json!(503.0);

    let (output, _imbh) = doctor_with(spans, |url| base_args(Some(url)));

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        json_stdout(&output)["checks"],
        json!([
            found(10),
            ok("revision_hash"),
            failed("status_code", 4, &[1, 2, 3]),
            ok("span_name"),
        ])
    );
}

#[test]
fn a_span_name_without_a_route_fails_the_span_name_check() {
    let mut spans = rows(4);
    spans[0]["name"] = json!("GET");
    spans[2]["name"] = json!("checkout");

    let (output, _imbh) = doctor_with(spans, |url| base_args(Some(url)));

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        json_stdout(&output)["checks"],
        json!([
            found(4),
            ok("revision_hash"),
            ok("status_code"),
            failed("span_name", 2, &[0, 2]),
        ])
    );
}

#[test]
fn no_span_fails_the_first_check_and_lists_no_other_with_exit_1() {
    let (output, imbh) = doctor_with(Vec::new(), |url| {
        with(base_args(Some(url)), "--run-id", "smoke-42")
    });

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        json_stdout(&output),
        report("checks_failed", vec![found(0)])
    );
    assert_eq!(imbh.request_count(), 1);
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "revgate: 0 spans, failed checks: spans_found\n"
    );
}

#[test]
fn a_resent_span_counts_once_and_names_its_trace_once() {
    let mut spans = Vec::new();
    for i in 0..5 {
        let mut span = row(i);
        span["revision"] = json!(null);
        let mut resent = span.clone();
        resent["trace_id"] = json!(trace_id(i));
        spans.extend([span.clone(), resent, span]);
    }
    let mut same_trace = row(0);
    same_trace["span_id"] = json!("00000000000000ff");
    same_trace["revision"] = json!(null);
    spans.push(same_trace);

    let (output, _imbh) = doctor_with(spans, |url| base_args(Some(url)));

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        json_stdout(&output)["checks"],
        json!([
            found(6),
            failed("revision_hash", 6, &[0, 1, 2]),
            ok("status_code"),
            ok("span_name"),
        ])
    );
}

#[test]
fn more_rows_than_the_limit_mark_the_report_truncated() {
    let (over, _imbh) = doctor_with(rows(10_001), |url| base_args(Some(url)));
    let (at_limit, _imbh) = doctor_with(rows(10_000), |url| base_args(Some(url)));

    assert_eq!(over.status.code(), Some(0));
    let over = json_stdout(&over);
    assert_eq!(over["truncated"], true);
    assert_eq!(over["checks"][0], found(10_000));
    assert_eq!(at_limit.status.code(), Some(0));
    assert_eq!(json_stdout(&at_limit)["truncated"], false);
}

#[test]
fn rows_that_share_a_span_id_and_differ_are_a_query_failure_with_exit_4() {
    let mut spans = rows(10);
    let mut other = row(7);
    other["has_run_id"] = json!(0);
    spans.push(other);

    let (output, _imbh) = doctor_with(spans, |url| base_args(Some(url)));

    assert_eq!(output.status.code(), Some(4));
    let report = json_stdout(&output);
    assert_eq!(report["status"], "query_failed");
    let error = report["error"].as_str().unwrap();
    assert!(error.contains(&trace_id(7)), "{error}");
}

#[test]
fn a_row_without_ids_is_a_query_failure_with_exit_4() {
    let mut no_trace = row(1);
    no_trace["trace_id"] = json!(null);
    let mut no_span = row(1);
    no_span.as_object_mut().unwrap().remove("span_id");
    let mut bad_flag = row(1);
    bad_flag["has_run_id"] = json!("true");
    for case in [no_trace, no_span, bad_flag] {
        let (output, _imbh) = doctor_with(vec![case.clone()], |url| base_args(Some(url)));

        assert_eq!(output.status.code(), Some(4), "{case}");
        assert_eq!(json_stdout(&output)["status"], "query_failed");
    }
}

#[test]
fn an_imbh_error_status_is_a_query_failure_with_exit_4() {
    let imbh = FakeImbh::start(|_| (400, r#"{"error":"boom"}"#.to_owned()));

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(4));
    let report = json_stdout(&output);
    assert_eq!(report["status"], "query_failed");
    let error = report["error"].as_str().unwrap();
    assert!(error.contains("400") && error.contains("boom"), "{error}");
    assert_eq!(imbh.request_count(), 1);
}

#[test]
fn an_unparseable_response_is_a_query_failure_with_exit_4() {
    let imbh = FakeImbh::start(|_| (200, r#"[{"trace_id":NaN}]"#.to_owned()));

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
fn a_slow_imbh_is_a_query_failure_with_exit_4_within_the_timeout() {
    let imbh = FakeImbh::start(|_| {
        thread::sleep(Duration::from_secs(8));
        (200, "[]".to_owned())
    });
    let args = with(base_args(Some(&imbh.url)), "--timeout", "3s");

    common::warm_up();
    let started = Instant::now();
    let output = run(&args);
    let elapsed = started.elapsed();

    assert_eq!(output.status.code(), Some(4));
    assert!(elapsed < Duration::from_millis(3800), "took {elapsed:?}");
    assert!(
        imbh.first_request_at().elapsed() < Duration::from_secs(3),
        "the command ran past --timeout 3s after its query"
    );
    assert_eq!(imbh.request_count(), 1);
    assert_eq!(json_stdout(&output)["status"], "query_failed");
}

#[test]
fn the_imbh_url_can_come_from_the_environment() {
    let imbh = FakeImbh::serving(rows(3));

    let output = run_with_env(&base_args(None), &[("REVGATE_IMBH_URL", &imbh.url)]);

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(json_stdout(&output)["checks"][0], found(3));
}

#[test]
fn stderr_reports_the_spans_and_the_failed_checks() {
    let mut spans = rows(6);
    spans[0]["name"] = json!("GET");
    spans[1]["revision"] = json!(null);

    let (output, _imbh) = doctor_with(spans, |url| base_args(Some(url)));

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        stderr,
        "revgate: 6 spans, failed checks: revision_hash, span_name\n"
    );
}

#[test]
fn argument_errors_exit_2_with_empty_stdout() {
    let unreachable = Some("http://127.0.0.1:9");
    let without_deployment: Vec<String> = base_args(unreachable)
        .into_iter()
        .filter(|a| a != "--deployment" && a != "checkout")
        .collect();
    let cases = [
        without_deployment,
        with(base_args(unreachable), "--run-id", "smoke-42' OR '1'='1"),
        with(base_args(unreachable), "--namespace", "de mo"),
        with(base_args(unreachable), "--route", "GET /\n"),
        with(base_args(unreachable), "--route", ""),
        with(base_args(unreachable), "--timeout", "0s"),
        with(base_args(unreachable), "--timeout", "86401s"),
        with(base_args(unreachable), "--baseline", "64b8d95f77"),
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
fn the_attribute_flags_name_the_attributes_that_doctor_reads() {
    let imbh = FakeImbh::serving(Vec::new());
    let mut args = with(base_args(Some(&imbh.url)), "--run-id", "smoke-42");
    args.extend(
        [
            "--revision-attribute",
            "service.version",
            "--run-id-attribute",
            "test.run",
            "--status-attribute",
            "status",
        ]
        .map(String::from),
    );

    assert_eq!(run(&args).status.code(), Some(1));

    let sql = imbh.first_sql();
    for part in [
        "left(json_get_str(resource, 'service.version'), 64) AS revision",
        "CASE WHEN json_get_str(attributes, 'test.run') IS NULL THEN 0 ELSE 1 END AS has_run_id",
        "CASE WHEN abs(json_get_num(attributes, 'status')) < 1e300 \
         THEN json_get_num(attributes, 'status') END AS http_status",
        "AND (json_get_str(attributes, 'test.run') IS NULL \
         OR json_get_str(attributes, 'test.run') = 'smoke-42')",
    ] {
        assert!(sql.contains(part), "{part}: {sql}");
    }
    for default in [
        "pod-template-hash",
        "revgate.run_id",
        "http.response.status_code",
    ] {
        assert!(!sql.contains(default), "{default}: {sql}");
    }
}

#[test]
fn each_check_of_an_attribute_names_the_attribute_that_the_flag_chose() {
    let mut spans = rows(3);
    spans[1]["revision"] = json!(null);
    spans[2]["http_status"] = json!(null);
    let flags = [
        "--run-id",
        "smoke-42",
        "--revision-attribute",
        "service.version",
        "--run-id-attribute",
        "test.run",
        "--status-attribute",
        "status",
    ];

    let (output, _imbh) = doctor_with(spans.clone(), |url| {
        let mut args = base_args(Some(url));
        args.extend(flags.map(String::from));
        args
    });

    assert_eq!(output.status.code(), Some(1));
    let checks = &json_stdout(&output)["checks"];
    assert_eq!(checks[1]["name"], "revision_hash");
    assert_eq!(checks[1]["attribute"], "service.version");
    assert_eq!(checks[2]["name"], "run_id");
    assert_eq!(checks[2]["attribute"], "test.run");
    assert_eq!(checks[3]["name"], "status_code");
    assert_eq!(checks[3]["attribute"], "status");
    assert_eq!(checks[4]["name"], "span_name");
    assert!(checks[4].get("attribute").is_none(), "{checks}");

    let (text, _imbh) = doctor_with(spans, |url| {
        let mut args = base_args(Some(url));
        args.extend(flags.map(String::from));
        args.extend(["--output".to_owned(), "text".to_owned()]);
        args
    });
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.contains("fix     set the resource attribute service.version to"),
        "{text}"
    );
    assert!(
        text.contains("fix     set status to a whole number"),
        "{text}"
    );
    assert!(!text.contains("http.response.status_code"), "{text}");
}

#[test]
fn imbh_receives_the_deployment_and_only_the_filters_given() {
    let columns = "hex(trace_id) AS trace_id, hex(span_id) AS span_id, \
                   left(name, 513) AS name, \
                   left(json_get_str(resource, 'k8s.pod.label.pod-template-hash'), 64) AS revision, \
                   CASE WHEN json_get_str(attributes, 'revgate.run_id') IS NULL THEN 0 ELSE 1 END AS has_run_id, \
                   CASE WHEN abs(json_get_num(attributes, 'http.response.status_code')) < 1e300 \
                   THEN json_get_num(attributes, 'http.response.status_code') END AS http_status";
    let plain = FakeImbh::serving(Vec::new());
    let filtered = FakeImbh::serving(Vec::new());
    let filtered_args = with(
        with(base_args(Some(&filtered.url)), "--run-id", "smoke-42"),
        "--route",
        "GET /it's",
    );

    assert_eq!(run(&base_args(Some(&plain.url))).status.code(), Some(1));
    assert_eq!(run(&filtered_args).status.code(), Some(1));

    for (imbh, filters) in [(&plain, false), (&filtered, true)] {
        let sql = imbh.first_sql();
        assert_eq!(
            sql.strip_prefix("SELECT ")
                .and_then(|rest| rest.split_once(" FROM spans "))
                .map(|(columns, _)| columns),
            Some(columns),
            "{sql}"
        );
        assert!(sql.contains("kind = 'SERVER'"), "{sql}");
        assert!(sql.contains("'k8s.namespace.name') = 'demo'"), "{sql}");
        assert!(sql.contains("'k8s.deployment.name') = 'checkout'"), "{sql}");
        assert!(
            sql.ends_with(" ORDER BY start_time DESC LIMIT 10001"),
            "{sql}"
        );
        assert_eq!(
            sql.contains(
                "AND (json_get_str(attributes, 'revgate.run_id') IS NULL \
                 OR json_get_str(attributes, 'revgate.run_id') = 'smoke-42')"
            ),
            filters,
            "{sql}"
        );
        assert_eq!(sql.contains("AND name = 'GET /it''s'"), filters, "{sql}");
    }
}

#[test]
fn schema_doctor_prints_the_schema_with_every_status() {
    let output = run(&["schema".to_owned(), "doctor".to_owned()]);

    assert_eq!(output.status.code(), Some(0));
    let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(printed, schema());
    let in_schema: BTreeSet<String> = printed["properties"]["status"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    let in_rust: BTreeSet<String> = Status::DOCTOR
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
    let healthy = report("ok", vec![found(2), ok("revision_hash"), ok("span_name")]);
    let broken = report(
        "checks_failed",
        vec![found(2), failed("revision_hash", 1, &[1]), ok("span_name")],
    );
    let validator = jsonschema::validator_for(&schema()).unwrap();
    assert!(validator.is_valid(&healthy));
    assert!(validator.is_valid(&broken));
    assert!(validator.is_valid(&report("checks_failed", vec![found(0)])));
    let invalid = [
        report("ok", vec![found(2), failed("revision_hash", 1, &[1])]),
        report("checks_failed", vec![found(2), ok("revision_hash")]),
        report("checks_failed", vec![found(0), ok("revision_hash")]),
        report("ok", vec![found(0)]),
        report("ok", vec![found(2)]),
        report("ok", vec![ok("revision_hash"), found(2)]),
        report(
            "checks_failed",
            vec![found(2), failed("revision_hash", 1, &[1, 2, 3, 4])],
        ),
        report(
            "checks_failed",
            vec![found(2), failed("revision_hash", 1, &[])],
        ),
        report(
            "checks_failed",
            vec![found(2), failed("revision_hash", 0, &[1])],
        ),
        report("ok", vec![found(2), ok("route")]),
        report("pass", vec![found(2), ok("revision_hash")]),
    ];
    for output in invalid {
        assert!(!validator.is_valid(&output), "accepted: {output}");
    }
    let mut no_attribute = healthy.clone();
    no_attribute["checks"][1]
        .as_object_mut()
        .unwrap()
        .remove("attribute");
    let mut named_span_name = healthy.clone();
    named_span_name["checks"][2]["attribute"] = json!("http.route");
    let mut spaced_attribute = broken.clone();
    spaced_attribute["checks"][1]["attribute"] = json!("pod template hash");
    for output in [no_attribute, named_span_name, spaced_attribute] {
        assert!(!validator.is_valid(&output), "accepted: {output}");
    }
    let mut upper = broken.clone();
    upper["checks"][1]["trace_ids"][0] = json!(trace_id(1).replace('0', "A"));
    assert!(!validator.is_valid(&upper), "{upper}");
    let mut no_truncated = healthy.clone();
    no_truncated.as_object_mut().unwrap().remove("truncated");
    assert!(!validator.is_valid(&no_truncated), "{no_truncated}");
    let mut extra = healthy;
    extra["error"] = json!("boom");
    assert!(!validator.is_valid(&extra), "{extra}");
}

mod text {
    use super::*;
    use common::{next_commands, text_stdout, with_output};

    fn both(args: &[String]) -> (Output, Value, String) {
        let json = run(&with_output(args, "json"));
        let text = run(&with_output(args, "text"));
        assert_eq!(text.status.code(), json.status.code());
        (text.clone(), json_stdout(&json), text_stdout(&text))
    }

    #[test]
    fn each_check_is_a_line_of_the_json_values_and_a_failed_one_names_its_traces() {
        let mut spans = rows(100);
        for i in [70, 12, 55, 31] {
            spans[i]["revision"] = json!(null);
        }
        spans[3]["name"] = json!("checkout");
        let imbh = FakeImbh::serving(spans);
        let args = with(base_args(Some(&imbh.url)), "--run-id", "smoke-42");

        let (output, json, text) = both(&args);

        assert_eq!(output.status.code(), Some(1));
        assert!(
            text.starts_with("CHECKS FAILED  2 of 5 checks failed\n"),
            "{text}"
        );
        let checks = json["checks"].as_array().unwrap();
        let lines: Vec<&str> = text.lines().collect();
        for check in checks {
            let name = check["name"].as_str().unwrap();
            let at = lines
                .iter()
                .position(|line| line.split_whitespace().nth(1) == Some(name))
                .unwrap_or_else(|| panic!("no line of {name}: {text}"));
            let words: Vec<&str> = lines[at].split_whitespace().collect();
            assert_eq!(words[0], check["result"].as_str().unwrap());
            match check.get("spans") {
                Some(spans) => assert_eq!(words[2..], [spans.to_string().as_str(), "spans"]),
                None => assert_eq!(
                    words[2..],
                    [check["failing"].to_string().as_str(), "failing"]
                ),
            }
            let shown: Vec<&str> = lines[at + 1..]
                .iter()
                .take_while(|line| line.starts_with("          "))
                .filter(|line| !line.trim_start().starts_with("fix "))
                .map(|line| line.split_whitespace().last().unwrap())
                .collect();
            let trace_ids: Vec<&str> = check
                .get("trace_ids")
                .map(|ids| {
                    ids.as_array()
                        .unwrap()
                        .iter()
                        .map(|id| id.as_str().unwrap())
                        .collect()
                })
                .unwrap_or_default();
            assert_eq!(shown, trace_ids, "{name}: {text}");
            let fix = lines
                .get(at + 1)
                .is_some_and(|line| line.trim_start().starts_with("fix "));
            assert_eq!(fix, check["result"] == "failed", "{name}: {text}");
        }
        let first = checks[1]["trace_ids"][0].as_str().unwrap();
        assert_eq!(
            next_commands(&text),
            [format!("revgate trace {first} --imbh-url {}", imbh.url)]
        );
    }

    #[test]
    fn every_check_passing_suggests_the_revisions_command_with_the_same_filters() {
        let imbh = FakeImbh::serving(rows(3));
        let args = with(
            with(base_args(Some(&imbh.url)), "--run-id", "smoke-42"),
            "--route",
            "GET /checkout",
        );

        let (output, _, text) = both(&args);

        assert_eq!(output.status.code(), Some(0));
        assert!(
            text.starts_with("OK  every check passed in 3 spans\n"),
            "{text}"
        );
        assert_eq!(
            next_commands(&text),
            [format!(
                "revgate revisions --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout' --imbh-url {}",
                imbh.url
            )]
        );
    }
}
