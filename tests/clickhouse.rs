#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use std::net::TcpListener;
use std::process::Output;
use std::time::{SystemTime, UNIX_EPOCH};

use common::{FakeImbh, clickhouse_body, run_with_env};

use revgate::report::{COMPARE_SCHEMA, DOCTOR_SCHEMA, REVISIONS_SCHEMA, TRACE_SCHEMA};
use serde_json::{Value, json};

const BASELINE: &str = "64b8d95f77";
const CANDIDATE: &str = "75bc9649b6";
const USER: &str = "revgate_reader";
const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const START: i64 = 1_795_923_924_449_006_000;

fn password() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("pw-{}-{nanos:x}", std::process::id())
}

fn trace_id(revision: &str, index: usize) -> String {
    let prefix = if revision == BASELINE { 0xb } else { 0xc };
    format!("{prefix:x}{index:031x}")
}

fn row(revision: &str, index: usize, http_status: &str) -> Value {
    json!({
        "trace_id": trace_id(revision, index),
        "span_id": format!("{index:016x}"),
        "route": "GET /checkout",
        "revision": revision,
        "http_status": http_status,
    })
}

fn rows(revision: &str, count: usize, failures: usize) -> Vec<Value> {
    (0..count)
        .map(|i| row(revision, i, if i < failures { "500" } else { "200" }))
        .collect()
}

fn clickhouse(rows: Vec<Value>) -> FakeImbh {
    let body = clickhouse_body(rows);
    FakeImbh::start(move |_| (200, body.clone()))
}

fn store_args(url: &str) -> Vec<String> {
    ["--store", "clickhouse", "--clickhouse-url", url]
        .map(String::from)
        .to_vec()
}

fn compare_args(url: &str) -> Vec<String> {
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
        "--timeout",
        "5s",
        "--poll-interval",
        "50ms",
    ]
    .map(String::from)
    .to_vec();
    args.extend(store_args(url));
    args
}

fn with(mut args: Vec<String>, flag: &str, value: &str) -> Vec<String> {
    match args.iter().position(|a| a == flag) {
        Some(at) => args[at + 1] = value.to_owned(),
        None => args.extend([flag.to_owned(), value.to_owned()]),
    }
    args
}

fn login(password: &str) -> Vec<(&'static str, String)> {
    vec![
        ("REVGATE_CLICKHOUSE_USER", USER.to_owned()),
        ("REVGATE_CLICKHOUSE_PASSWORD", password.to_owned()),
    ]
}

fn run(args: &[String], vars: &[(&str, String)]) -> Output {
    let vars: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
    run_with_env(args, &vars)
}

fn stdout_and_stderr(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn json_stdout(output: &Output, schema: &str) -> Value {
    common::json_stdout(output, &serde_json::from_str(schema).unwrap())
}

#[test]
fn clickhouse_strict_absolute_bounds() {
    for (n, f, code) in [(2994, 0, 3), (2995, 0, 0), (3000, 1, 3), (3000, 4, 1)] {
        let mut spans = rows(BASELINE, n, 0);
        spans.extend(rows(CANDIDATE, n, f));
        let server = clickhouse(spans);
        let mut args = with(
            compare_args(&server.url),
            "--expected-per-revision",
            &n.to_string(),
        );
        args.extend(["--strict", "--max-5xx-pct", "0.1"].map(String::from));
        let output = run(&args, &[]);
        assert_eq!(
            output.status.code(),
            Some(code),
            "{}",
            stdout_and_stderr(&output)
        );
        let report = json_stdout(&output, COMPARE_SCHEMA);
        assert_eq!(
            report["policy"]["confidence"]["candidate_upper_pct"]
                .as_f64()
                .unwrap()
                <= 0.1,
            code == 0
        );
    }
}

#[test]
fn clickhouse_ceiling_matrix() {
    for (b, c, code) in [
        (5, 10, 0),
        (5, 11, 1),
        (9, 11, 1),
        (0, 6, 1),
        (200, 200, 1),
        (200, 1, 3),
    ] {
        let mut spans = rows(BASELINE, 10000, b);
        spans.extend(rows(CANDIDATE, 10000, c));
        let server = clickhouse(spans);
        let mut args = with(
            compare_args(&server.url),
            "--expected-per-revision",
            "10000",
        );
        args.extend(
            [
                "--max-delta-pp",
                "0.05",
                "--max-5xx-pct",
                "0.1",
                "--ceiling-scope",
                "both",
            ]
            .map(String::from),
        );
        let output = run(&args, &[]);
        assert_eq!(
            output.status.code(),
            Some(code),
            "{}",
            stdout_and_stderr(&output)
        );
        let report = json_stdout(&output, COMPARE_SCHEMA);
        assert_eq!(
            report["policy"]["candidate"],
            if c > 10 {
                "above_ceiling"
            } else {
                "within_ceiling"
            }
        );
        assert_eq!(
            report["policy"]["baseline"],
            if b > 10 {
                "unhealthy_baseline"
            } else {
                "within_ceiling"
            }
        );
    }
}

#[test]
fn compare_judges_the_rows_of_clickhouse_with_the_rules_of_imbh() {
    let mut served = rows(BASELINE, 100, 0);
    served.extend(rows(CANDIDATE, 100, 10));
    served.extend(rows(CANDIDATE, 20, 10));
    let fake = clickhouse(served);

    let output = run(&compare_args(&fake.url), &[]);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report = json_stdout(&output, COMPARE_SCHEMA);
    assert_eq!(report["status"], "regression");
    assert_eq!(
        report["baseline"],
        json!({"revision": BASELINE, "observed": 100, "http_5xx": 0})
    );
    assert_eq!(
        report["candidate"],
        json!({"revision": CANDIDATE, "observed": 100, "http_5xx": 10})
    );
    assert_eq!(report["delta_pp"], json!(10.0));
    assert_eq!(
        report["evidence"],
        json!([
            {"trace_id": trace_id(CANDIDATE, 0), "http_status": 500},
            {"trace_id": trace_id(CANDIDATE, 1), "http_status": 500},
            {"trace_id": trace_id(CANDIDATE, 2), "http_status": 500},
        ])
    );
}

#[test]
fn one_regressed_route_of_two_in_clickhouse_is_a_regression_that_names_it() {
    let mut served = rows(BASELINE, 100, 0);
    served.extend(rows(CANDIDATE, 100, 0));
    for (revision, failures) in [(BASELINE, 0), (CANDIDATE, 10)] {
        served.extend((0..100).map(|i| {
            let mut cart = row(revision, 100 + i, if i < failures { "500" } else { "200" });
            cart["route"] = json!("POST /cart");
            cart
        }));
    }
    let fake = clickhouse(served);
    let mut args = compare_args(&fake.url);
    args.extend(["--route".to_owned(), "POST /cart".to_owned()]);

    let output = run(&args, &[]);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report = json_stdout(&output, COMPARE_SCHEMA);
    assert_eq!(report["status"], "regression");
    let statuses: Vec<(&Value, &Value)> = report["routes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|route| (&route["route"], &route["status"]))
        .collect();
    assert_eq!(
        statuses,
        [
            (&json!("GET /checkout"), &json!("pass")),
            (&json!("POST /cart"), &json!("regression")),
        ]
    );
}

#[test]
fn every_value_reaches_clickhouse_as_a_query_parameter_and_none_in_the_sql() {
    let fake = clickhouse(Vec::new());

    let output = run(
        &with(compare_args(&fake.url), "--timeout", "1s"),
        &login(&password()),
    );

    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let queries = fake.clickhouse_queries();
    let query = &queries[0];
    assert_eq!(query.path, "/");
    let mut params = query.params();
    params.sort();
    let mut expected: Vec<(String, String)> = [
        ("baseline", BASELINE),
        ("candidate", CANDIDATE),
        ("database", "otel"),
        ("deployment", "checkout"),
        ("namespace", "demo"),
        ("revision_attribute", "k8s.pod.label.pod-template-hash"),
        ("routes", "['GET /checkout']"),
        ("run_id", "smoke-42"),
        ("run_id_attribute", "revgate.run_id"),
        ("status_attribute", "http.response.status_code"),
        ("table", "otel_traces"),
    ]
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .to_vec();
    expected.sort();
    assert_eq!(params, expected);
    assert_eq!(
        query.url_fields.len(),
        expected.len(),
        "{:?}",
        query.url_fields
    );
    for value in [
        BASELINE,
        CANDIDATE,
        "otel",
        "demo",
        "smoke-42",
        "/checkout",
        "pod-template-hash",
        "revgate.run_id",
        "http.response.status_code",
    ] {
        assert!(
            !query.sql.contains(value),
            "{value} is in the SQL: {}",
            query.sql
        );
    }
    for (name, _) in &expected {
        assert!(
            query.sql.contains(&format!("{{{name}:")),
            "{name}: {}",
            query.sql
        );
    }
    assert!(query.sql.ends_with(" FORMAT JSON"), "{}", query.sql);
}

#[test]
fn the_attribute_flags_reach_clickhouse_as_query_parameters() {
    let fake = clickhouse(
        rows(BASELINE, 100, 0)
            .into_iter()
            .chain(rows(CANDIDATE, 100, 0))
            .collect(),
    );
    let mut args = compare_args(&fake.url);
    args.extend(
        [
            "--revision-attribute",
            "k8s.pod.label.app.kubernetes.io/version",
            "--status-attribute",
            "status",
        ]
        .map(String::from),
    );

    let output = run(
        &args,
        &[("REVGATE_RUN_ID_ATTRIBUTE", "test.run".to_owned())],
    );

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let query = &fake.clickhouse_queries()[0];
    assert_eq!(
        query.param("revision_attribute"),
        Some("k8s.pod.label.app.kubernetes.io/version")
    );
    assert_eq!(query.param("run_id_attribute"), Some("test.run"));
    assert_eq!(query.param("status_attribute"), Some("status"));
    for name in ["app.kubernetes.io", "test.run", "'status'"] {
        assert!(!query.sql.contains(name), "{name}: {}", query.sql);
    }
}

#[test]
fn the_routes_reach_clickhouse_as_one_array_with_quotes_and_backslashes_escaped() {
    let fake = clickhouse(Vec::new());

    let output = run(
        &with(
            with(compare_args(&fake.url), "--timeout", "1s"),
            "--route",
            "GET /o'b\\r+\\N \"x\"",
        ),
        &[],
    );

    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(
        fake.clickhouse_queries()[0].param("routes"),
        Some("['GET /o\\'b\\\\r+\\\\N \"x\"']")
    );
}

#[test]
fn the_database_and_the_table_are_flags_and_environment_variables() {
    let fake = clickhouse(Vec::new());
    let args = with(
        with(compare_args(&fake.url), "--timeout", "1s"),
        "--clickhouse-database",
        "traces_2",
    );

    let output = run(
        &args,
        &[("REVGATE_CLICKHOUSE_TABLE", "otel_traces_v2".to_owned())],
    );

    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let query = &fake.clickhouse_queries()[0];
    assert_eq!(query.param("database"), Some("traces_2"));
    assert_eq!(query.param("table"), Some("otel_traces_v2"));
}

#[test]
fn a_database_or_table_name_outside_the_rule_is_an_argument_error_with_exit_2() {
    let fake = clickhouse(Vec::new());
    for flag in ["--clickhouse-database", "--clickhouse-table"] {
        for name in ["", "otel.otel_traces", "a b", "x;DROP", "t`", "caf\u{e9}"] {
            let output = run(&with(compare_args(&fake.url), flag, name), &[]);

            assert_eq!(output.status.code(), Some(2), "{flag} {name:?}");
            assert!(output.stdout.is_empty());
        }
    }
    assert_eq!(fake.request_count(), 0);
}

#[test]
fn the_store_and_the_url_can_come_from_the_environment() {
    let fake = clickhouse(vec![timed_row(BASELINE, 0, START)]);
    let args: Vec<String> = [
        "revisions",
        "--namespace",
        "demo",
        "--deployment",
        "checkout",
    ]
    .map(String::from)
    .to_vec();

    let output = run(
        &args,
        &[
            ("REVGATE_STORE", "clickhouse".to_owned()),
            ("REVGATE_CLICKHOUSE_URL", fake.url.clone()),
        ],
    );

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let queries = fake.clickhouse_queries();
    assert_eq!(queries.len(), 1);
    assert_eq!(queries[0].param("deployment"), Some("checkout"));
}

#[test]
fn the_user_and_the_password_come_from_the_environment_as_headers() {
    let fake = clickhouse(Vec::new());
    let secret = password();

    let output = run(
        &with(compare_args(&fake.url), "--timeout", "1s"),
        &login(&secret),
    );

    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let query = &fake.clickhouse_queries()[0];
    assert_eq!(query.header("x-clickhouse-user"), Some(USER));
    assert_eq!(query.header("x-clickhouse-key"), Some(secret.as_str()));
    assert!(query.header("authorization").is_none());
    assert!(!fake.request_lines()[0].contains(&secret));
    assert!(!query.sql.contains(&secret));
    assert!(!stdout_and_stderr(&output).contains(&secret));
}

#[test]
fn without_credentials_no_credential_header_is_sent() {
    let fake = clickhouse(Vec::new());

    let output = run(
        &with(compare_args(&fake.url), "--timeout", "1s"),
        &[
            ("REVGATE_CLICKHOUSE_USER", String::new()),
            ("REVGATE_CLICKHOUSE_PASSWORD", String::new()),
        ],
    );

    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let query = &fake.clickhouse_queries()[0];
    assert!(query.header("x-clickhouse-user").is_none());
    assert!(query.header("x-clickhouse-key").is_none());
}

#[test]
fn there_is_no_flag_for_the_user_or_the_password() {
    for flag in ["--clickhouse-user", "--clickhouse-password", "--password"] {
        let output = run(&with(compare_args("http://127.0.0.1:1"), flag, "x"), &[]);

        assert_eq!(output.status.code(), Some(2), "{flag}");
    }
}

#[test]
fn the_password_never_reaches_stdout_or_stderr_when_the_query_fails() {
    let secret = password();
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let echo = format!("Code: 516. DB::Exception: {USER}: Authentication failed");
    let answers: Vec<(u16, String)> = vec![
        (403, echo),
        (500, "Code: 60. DB::Exception: Unknown table".to_owned()),
        (200, "not json".to_owned()),
        (
            200,
            clickhouse_body(vec![row(CANDIDATE, 1, "200"), row(CANDIDATE, 1, "500")]),
        ),
    ];
    for (status, body) in answers {
        let fake = FakeImbh::start(move |_| (status, body.clone()));

        let output = run(&compare_args(&fake.url), &login(&secret));

        assert_eq!(output.status.code(), Some(4), "{output:?}");
        assert!(!stdout_and_stderr(&output).contains(&secret));
    }
    let output = run(&compare_args(&closed), &login(&secret));
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    assert!(!stdout_and_stderr(&output).contains(&secret));
}

#[test]
fn a_clickhouse_error_is_a_query_failure_that_names_clickhouse() {
    let fake = FakeImbh::start(|_| (404, "Code: 60. DB::Exception: Unknown table".to_owned()));

    let output = run(&compare_args(&fake.url), &[]);

    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let report = json_stdout(&output, COMPARE_SCHEMA);
    assert_eq!(report["status"], "query_failed");
    assert_eq!(
        report["error"],
        format!(
            "ClickHouse answered 404 at {}/: Code: 60. DB::Exception: Unknown table",
            fake.url
        )
    );
}

#[test]
fn rows_of_one_span_that_differ_are_a_query_failure_that_names_the_span() {
    let fake = clickhouse(vec![row(CANDIDATE, 7, "200"), row(CANDIDATE, 7, "500")]);

    let output = run(&compare_args(&fake.url), &[]);

    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let error = json_stdout(&output, COMPARE_SCHEMA)["error"].clone();
    assert_eq!(
        error,
        format!(
            "ClickHouse row 1: trace_id {} span_id 0000000000000007 has revision {CANDIDATE} and status 500, \
             and an earlier row of the same span has revision {CANDIDATE} and status 200",
            trace_id(CANDIDATE, 7)
        )
    );
}

#[test]
fn a_status_that_is_not_a_whole_number_from_100_to_599_is_a_query_failure() {
    for status in ["", "five hundred", "500.5", "NaN", "700", " 500"] {
        let mut served = rows(BASELINE, 100, 0);
        served.push(row(CANDIDATE, 0, status));
        let fake = clickhouse(served);

        let output = run(&compare_args(&fake.url), &[]);

        assert_eq!(output.status.code(), Some(4), "{status:?}: {output:?}");
    }
}

#[test]
fn a_numeric_status_text_counts_as_its_number() {
    let mut served = rows(BASELINE, 100, 0);
    served.extend((0..100).map(|i| row(CANDIDATE, i, if i < 3 { "500.0" } else { "200" })));
    let fake = clickhouse(served);

    let output = run(&compare_args(&fake.url), &[]);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let report = json_stdout(&output, COMPARE_SCHEMA);
    assert_eq!(report["candidate"]["http_5xx"], 3);
}

#[test]
fn a_url_with_a_user_a_password_or_a_query_is_an_argument_error_that_does_not_show_it() {
    let secret = password();
    for url in [
        format!("http://reader:{secret}@127.0.0.1:8123"),
        format!("http://{secret}@127.0.0.1:8123/"),
        format!("http://127.0.0.1:8123/?password={secret}"),
        format!("http://127.0.0.1:8123/#{secret}"),
    ] {
        for from_env in [false, true] {
            let (args, vars) = if from_env {
                let mut args = compare_args("http://127.0.0.1:1");
                args.truncate(args.len() - 2);
                (args, vec![("REVGATE_CLICKHOUSE_URL", url.clone())])
            } else {
                (compare_args(&url), Vec::new())
            };

            let output = run(&args, &vars);

            assert_eq!(output.status.code(), Some(2));
            assert!(output.stdout.is_empty());
            assert!(!stdout_and_stderr(&output).contains(&secret));
        }
    }
}

#[test]
fn a_url_that_is_not_http_or_https_is_an_argument_error_with_exit_2() {
    for url in ["127.0.0.1:8123", "ftp://127.0.0.1", "http://", ""] {
        let output = run(&compare_args(url), &[]);

        assert_eq!(output.status.code(), Some(2), "{url:?}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn a_user_or_password_with_a_control_character_is_an_argument_error_that_does_not_show_it() {
    let secret = password();
    for (name, value) in [
        ("REVGATE_CLICKHOUSE_PASSWORD", format!("{secret}\n")),
        ("REVGATE_CLICKHOUSE_PASSWORD", format!("{secret}\u{7f}")),
        ("REVGATE_CLICKHOUSE_USER", format!("{secret}\r")),
    ] {
        let fake = clickhouse(Vec::new());

        let output = run(&compare_args(&fake.url), &[(name, value)]);

        assert_eq!(output.status.code(), Some(2), "{name}");
        assert!(output.stdout.is_empty());
        assert!(!stdout_and_stderr(&output).contains(&secret));
        assert_eq!(fake.request_count(), 0);
    }
}

#[test]
fn the_imbh_store_ignores_the_clickhouse_credentials() {
    let imbh = FakeImbh::serving(Vec::new());
    let args: Vec<String> = [
        "revisions",
        "--namespace",
        "demo",
        "--deployment",
        "checkout",
        "--imbh-url",
        &imbh.url,
    ]
    .map(String::from)
    .to_vec();

    let output = run(&args, &login(&format!("{}\n", password())));

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(imbh.request_lines()[0], "POST /api/query HTTP/1.1");
    assert!(
        imbh.requests.lock().unwrap()[0]
            .headers
            .iter()
            .all(|(name, _)| !name.starts_with("x-clickhouse"))
    );
}

fn timed_row(revision: &str, index: usize, start_ns: i64) -> Value {
    let mut row = row(revision, index, "200");
    row["start_ns"] = json!(start_ns);
    row
}

#[test]
fn revisions_reads_clickhouse_with_the_filters_as_parameters() {
    let fake = clickhouse(vec![
        timed_row(CANDIDATE, 0, START + 5_000),
        timed_row(BASELINE, 0, START),
        timed_row(BASELINE, 1, START + 1_000),
        timed_row(BASELINE, 1, START + 1_000),
    ]);
    let mut args: Vec<String> = [
        "revisions",
        "--namespace",
        "demo",
        "--deployment",
        "checkout",
        "--run-id",
        "smoke-42",
    ]
    .map(String::from)
    .to_vec();
    args.extend(store_args(&fake.url));

    let output = run(&args, &[]);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        json_stdout(&output, REVISIONS_SCHEMA)["revisions"],
        json!([
            {"revision": BASELINE, "observed": 2, "http_5xx": 0,
             "first_seen": "2026-11-29T03:45:24.449006000Z", "last_seen": "2026-11-29T03:45:24.449007000Z"},
            {"revision": CANDIDATE, "observed": 1, "http_5xx": 0,
             "first_seen": "2026-11-29T03:45:24.449011000Z", "last_seen": "2026-11-29T03:45:24.449011000Z"},
        ])
    );
    let mut params = fake.clickhouse_queries()[0].params();
    params.sort();
    assert_eq!(
        params,
        [
            ("database", "otel"),
            ("deployment", "checkout"),
            ("namespace", "demo"),
            ("revision_attribute", "k8s.pod.label.pod-template-hash"),
            ("run_id", "smoke-42"),
            ("run_id_attribute", "revgate.run_id"),
            ("status_attribute", "http.response.status_code"),
            ("table", "otel_traces"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
    );
}

#[test]
fn doctor_reads_clickhouse_and_checks_each_span() {
    let observed = |index: usize, name: &str, revision: &str, has_run_id: u8, status: &str| {
        json!({
            "trace_id": trace_id(BASELINE, index),
            "span_id": format!("{index:016x}"),
            "name": name,
            "revision": revision,
            "has_run_id": has_run_id,
            "http_status": status,
        })
    };
    let fake = clickhouse(vec![
        observed(0, "GET /checkout", BASELINE, 1, "200"),
        observed(1, "GET /checkout", "", 1, "200"),
        observed(2, "GET /checkout", BASELINE, 0, "200"),
        observed(3, "GET /checkout", BASELINE, 1, "NaN"),
        observed(4, "GET", BASELINE, 1, "500"),
    ]);
    let mut args: Vec<String> = [
        "doctor",
        "--namespace",
        "demo",
        "--deployment",
        "checkout",
        "--run-id",
        "smoke-42",
    ]
    .map(String::from)
    .to_vec();
    args.extend(store_args(&fake.url));

    let output = run(&args, &[]);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let checks = json_stdout(&output, DOCTOR_SCHEMA)["checks"].clone();
    let failing = |index: usize| json!([trace_id(BASELINE, index)]);
    assert_eq!(
        checks,
        json!([
            {"name": "spans_found", "result": "ok", "spans": 5},
            {"name": "revision_hash", "attribute": "k8s.pod.label.pod-template-hash", "result": "failed", "failing": 1, "trace_ids": failing(1)},
            {"name": "run_id", "attribute": "revgate.run_id", "result": "failed", "failing": 1, "trace_ids": failing(2)},
            {"name": "status_code", "attribute": "http.response.status_code", "result": "failed", "failing": 1, "trace_ids": failing(3)},
            {"name": "span_name", "result": "failed", "failing": 1, "trace_ids": failing(4)},
        ])
    );
    assert_eq!(
        fake.clickhouse_queries()[0].param("run_id"),
        Some("smoke-42")
    );
}

fn trace_row(span: &str, parent: Option<&str>) -> Value {
    json!({
        "trace_id": TRACE,
        "span_id": span,
        "parent_span_id": parent,
        "name": "GET /checkout",
        "kind": "SERVER",
        "service": "checkout",
        "start_ns": START,
        "duration_ns": 5_000_000,
        "status_code": "ERROR",
        "status_message": "payment failed",
        "http_status": "500",
        "revision": "cccccccccc",
        "events": [
            ["log", {"message": "payment started"}],
            ["exception", {"exception.type": "PaymentError", "exception.message": "card declined", "exception.stacktrace": "at pay"}],
            ["exception", {"exception.message": "retry failed"}],
        ],
    })
}

#[test]
fn trace_reads_the_spans_and_the_exception_events_of_clickhouse() {
    let mut child = trace_row("00000000000000c1", Some("00000000000000a1"));
    child["kind"] = json!("INTERNAL");
    child["status_code"] = json!("UNSET");
    child["status_message"] = Value::Null;
    child["http_status"] = json!("");
    child["revision"] = Value::Null;
    child["service"] = Value::Null;
    child["start_ns"] = json!(START + 1_000);
    child["events"] = json!([]);
    let fake = clickhouse(vec![
        child,
        trace_row("00000000000000a1", None),
        trace_row("00000000000000a1", None),
    ]);
    let mut args: Vec<String> = ["trace", TRACE].map(String::from).to_vec();
    args.extend(store_args(&fake.url));

    let output = run(&args, &[]);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let report = json_stdout(&output, TRACE_SCHEMA);
    assert_eq!(report["span_count"], 2);
    assert_eq!(
        report["spans"],
        json!([
            {
                "span_id": "00000000000000a1",
                "parent_span_id": null,
                "name": "GET /checkout",
                "kind": "server",
                "service": "checkout",
                "start_time": "2026-11-29T03:45:24.449006000Z",
                "duration_ns": 5_000_000,
                "status_code": "error",
                "status_message": "payment failed",
                "http_status": 500,
                "revision": "cccccccccc",
                "exceptions": [
                    {"type": "PaymentError", "message": "card declined"},
                    {"type": null, "message": "retry failed"},
                ],
            },
            {
                "span_id": "00000000000000c1",
                "parent_span_id": "00000000000000a1",
                "name": "GET /checkout",
                "kind": "internal",
                "service": null,
                "start_time": "2026-11-29T03:45:24.449007000Z",
                "duration_ns": 5_000_000,
                "status_code": "unset",
                "status_message": null,
                "http_status": null,
                "revision": null,
                "exceptions": [],
            },
        ])
    );
    let query = &fake.clickhouse_queries()[0];
    assert_eq!(query.param("trace_id"), Some(TRACE));
    assert!(!query.sql.contains(TRACE));
}

#[test]
fn a_trace_that_clickhouse_does_not_hold_is_not_found_with_exit_6() {
    let fake = clickhouse(Vec::new());
    let mut args: Vec<String> = ["trace", TRACE].map(String::from).to_vec();
    args.extend(store_args(&fake.url));

    let output = run(&args, &[]);

    assert_eq!(output.status.code(), Some(6), "{output:?}");
    assert_eq!(json_stdout(&output, TRACE_SCHEMA)["status"], "not_found");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!("revgate: trace {TRACE}: no spans in ClickHouse\n")
    );
}

#[test]
fn mutation_partial_clickhouse_never_approves_enough_spans() {
    let mut spans = rows(BASELINE, 100, 0);
    spans.extend(rows(CANDIDATE, 100, 0));
    let check = |body: Value, header: &'static str| {
        let server = FakeImbh::with_header(header, body.to_string());
        let out = run(&compare_args(&server.url), &login(&password()));
        assert_eq!(out.status.code(), Some(4));
        assert_eq!(json_stdout(&out, COMPARE_SCHEMA)["status"], "query_failed");
        assert!(!stdout_and_stderr(&out).contains("redaction-sentinel"));
    };
    for count in [0, 199, 201] {
        check(json!({"data":spans,"rows":count}), "");
    }
    check(json!({"data":spans}), "");
    check(
        json!({"data":spans,"rows":200,"exception":"redaction-sentinel"}),
        "",
    );
    check(
        json!({"data":spans,"rows":200}),
        "X-ClickHouse-Exception-Code: 159\r\n",
    );
}
