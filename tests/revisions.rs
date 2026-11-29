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

use common::{FakeImbh, Listener, kubeconfig, run_with_env};
use revgate::report::{REVISIONS_SCHEMA, Status};
use serde_json::{Value, json};

const OLDER: &str = "75bc9649b6";
const NEWER: &str = "64b8d95f77";
const OLDER_START: i64 = 1_795_920_847_224_467_000;
const NEWER_START: i64 = 1_795_920_907_000_000_000;

fn trace_id(revision: &str, index: usize) -> String {
    let prefix = if revision == OLDER { 0xa } else { 0xb };
    format!("{prefix:x}{index:031x}")
}

fn row(revision: &str, index: usize, http_status: Value, start_ns: i64) -> Value {
    json!({
        "trace_id": trace_id(revision, index).to_uppercase(),
        "span_id": format!("{index:016X}"),
        "revision": revision,
        "http_status": http_status,
        "start_ns": start_ns,
    })
}

fn rows(revision: &str, count: usize, start: i64, failing: impl Fn(usize) -> bool) -> Vec<Value> {
    (0..count)
        .rev()
        .map(|i| {
            let status = if failing(i) { 500.0 } else { 200.0 };
            row(revision, i, json!(status), start + i as i64 * 1_000)
        })
        .collect()
}

fn base_args(url: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = [
        "revisions",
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
    serde_json::from_str(REVISIONS_SCHEMA).unwrap()
}

fn json_stdout(output: &Output) -> Value {
    common::json_stdout(output, &schema())
}

fn revision(name: &str, observed: u64, http_5xx: u64, first: &str, last: &str) -> Value {
    json!({
        "revision": name,
        "observed": observed,
        "http_5xx": http_5xx,
        "first_seen": first,
        "last_seen": last,
    })
}

#[test]
fn two_revisions_are_listed_oldest_first_with_exit_0() {
    let mut spans = rows(NEWER, 100, NEWER_START, |i| i < 7);
    spans.extend(rows(OLDER, 100, OLDER_START, |_| false));
    let imbh = FakeImbh::serving(spans);

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        json_stdout(&output),
        json!({
            "schema_version": 1,
            "status": "ok",
            "revisions": [
                revision(OLDER, 100, 0, "2026-11-29T02:54:07.224467000Z", "2026-11-29T02:54:07.224566000Z"),
                revision(NEWER, 100, 7, "2026-11-29T02:55:07.000000000Z", "2026-11-29T02:55:07.000099000Z"),
            ],
        })
    );
    assert_eq!(imbh.request_count(), 1);
}

#[test]
fn resent_spans_count_once() {
    let mut spans = Vec::new();
    for i in 0..50 {
        let older = row(
            OLDER,
            i,
            json!(if i < 5 { 503.0 } else { 200.0 }),
            OLDER_START + i as i64,
        );
        let mut resent = older.clone();
        resent["trace_id"] = json!(trace_id(OLDER, i));
        spans.extend([older.clone(), resent, older]);
    }
    let imbh = FakeImbh::serving(spans);

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        json_stdout(&output)["revisions"],
        json!([revision(
            OLDER,
            50,
            5,
            "2026-11-29T02:54:07.224467000Z",
            "2026-11-29T02:54:07.224467049Z"
        )])
    );
}

#[test]
fn revisions_that_start_together_are_ordered_by_name() {
    let spans = vec![
        row(OLDER, 1, json!(200.0), OLDER_START),
        row(NEWER, 2, json!(200.0), OLDER_START),
    ];
    let imbh = FakeImbh::serving(spans);

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(0));
    let names: Vec<Value> = json_stdout(&output)["revisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["revision"].clone())
        .collect();
    assert_eq!(names, vec![json!(NEWER), json!(OLDER)]);
}

#[test]
fn no_spans_give_an_empty_list_with_exit_0_after_one_query() {
    let imbh = FakeImbh::serving(Vec::new());

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        json_stdout(&output),
        json!({ "schema_version": 1, "status": "ok", "revisions": [] })
    );
    assert_eq!(imbh.request_count(), 1);
}

#[test]
fn the_imbh_url_can_come_from_the_environment() {
    let imbh = FakeImbh::serving(rows(OLDER, 3, OLDER_START, |_| false));

    let output = run_with_env(&base_args(None), &[("REVGATE_IMBH_URL", &imbh.url)]);

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(json_stdout(&output)["revisions"][0]["observed"], 3);
}

#[test]
fn stderr_reports_the_spans_and_revisions_found() {
    let mut spans = rows(OLDER, 4, OLDER_START, |_| false);
    spans.extend(rows(NEWER, 2, NEWER_START, |_| false));
    let imbh = FakeImbh::serving(spans);

    let output = run(&base_args(Some(&imbh.url)));

    assert_eq!(output.status.code(), Some(0));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(stderr, "revgate: 6 spans of 2 revisions\n");
}

#[test]
fn rows_that_share_a_span_id_and_differ_are_a_query_failure_with_exit_4() {
    let mut other_revision = row(NEWER, 7, json!(200.0), OLDER_START + 7_000);
    other_revision["trace_id"] = json!(trace_id(OLDER, 7));
    let conflicts = [
        row(OLDER, 7, json!(500.0), OLDER_START + 7_000),
        row(OLDER, 7, json!(200.0), OLDER_START + 7_001),
        other_revision,
    ];
    for conflict in conflicts {
        let mut spans = rows(OLDER, 100, OLDER_START, |_| false);
        spans.push(conflict);
        let imbh = FakeImbh::serving(spans);

        let output = run(&base_args(Some(&imbh.url)));

        assert_eq!(output.status.code(), Some(4));
        let report = json_stdout(&output);
        assert_eq!(report["status"], "query_failed");
        let error = report["error"].as_str().unwrap();
        assert!(error.contains(&trace_id(OLDER, 7)), "{error}");
        assert!(error.contains(&format!("{:016x}", 7)), "{error}");
    }
}

#[test]
fn a_row_that_breaks_the_rules_of_compare_is_a_query_failure_with_exit_4() {
    let mut no_start = row(OLDER, 1, json!(200.0), OLDER_START);
    no_start.as_object_mut().unwrap().remove("start_ns");
    let mut bad_revision = row(OLDER, 1, json!(200.0), OLDER_START);
    bad_revision["revision"] = json!("not a hash");
    let cases = [
        row(OLDER, 1, json!(null), OLDER_START),
        row(OLDER, 1, json!(500.5), OLDER_START),
        row(OLDER, 1, json!(700.0), OLDER_START),
        bad_revision,
        no_start,
    ];
    for case in cases {
        let imbh = FakeImbh::serving(vec![case.clone()]);

        let output = run(&base_args(Some(&imbh.url)));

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
fn argument_errors_exit_2_with_empty_stdout() {
    let unreachable = Some("http://127.0.0.1:9");
    let without_namespace: Vec<String> = base_args(unreachable)
        .into_iter()
        .filter(|a| a != "--namespace" && a != "demo")
        .collect();
    let cases = [
        without_namespace,
        with(base_args(unreachable), "--run-id", "smoke-42' OR '1'='1"),
        with(base_args(unreachable), "--deployment", "check out"),
        with(base_args(unreachable), "--route", "GET /\n"),
        with(base_args(unreachable), "--route", ""),
        with(base_args(unreachable), "--timeout", "soon"),
        with(base_args(unreachable), "--timeout", "0s"),
        with(base_args(unreachable), "--timeout", "86401s"),
        with(base_args(unreachable), "--baseline", OLDER),
        base_args(Some("http://")),
        base_args(Some("https://")),
        base_args(Some("ftp://127.0.0.1:9")),
        with(base_args(unreachable), "--kube-context", "kind-demo"),
        [
            base_args(unreachable),
            ["--cluster", "--kube-context", ""]
                .map(String::from)
                .to_vec(),
        ]
        .concat(),
    ];
    for args in cases {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(2), "args: {args:?}");
        assert!(output.stdout.is_empty(), "args: {args:?}");
    }
}

#[test]
fn the_attribute_flags_name_the_attributes_that_revisions_reads() {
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

    assert_eq!(run(&args).status.code(), Some(0));

    let sql = imbh.first_sql();
    for part in [
        "json_get_str(resource, 'service.version') AS revision",
        "json_get_num(attributes, 'status') AS http_status",
        "AND json_get_str(resource, 'service.version') IS NOT NULL",
        "AND json_get_str(attributes, 'test.run') = 'smoke-42'",
    ] {
        assert!(sql.contains(part), "{part}: {sql}");
    }
}

#[test]
fn imbh_receives_the_deployment_and_only_the_filters_given() {
    let columns = "hex(trace_id) AS trace_id, hex(span_id) AS span_id, \
                   json_get_str(resource, 'k8s.pod.label.pod-template-hash') AS revision, \
                   json_get_num(attributes, 'http.response.status_code') AS http_status, \
                   arrow_cast(start_time, 'Int64') AS start_ns";
    let plain = FakeImbh::serving(Vec::new());
    let filtered = FakeImbh::serving(Vec::new());
    let filtered_args = with(
        with(base_args(Some(&filtered.url)), "--run-id", "smoke-42"),
        "--route",
        "GET /it's",
    );

    assert_eq!(run(&base_args(Some(&plain.url))).status.code(), Some(0));
    assert_eq!(run(&filtered_args).status.code(), Some(0));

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
        assert_eq!(
            sql.contains("'revgate.run_id') = 'smoke-42'"),
            filters,
            "{sql}"
        );
        assert_eq!(sql.contains("name = 'GET /it''s'"), filters, "{sql}");
    }
}

#[test]
fn schema_revisions_prints_the_schema_with_every_status() {
    let output = run(&["schema".to_owned(), "revisions".to_owned()]);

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
    let in_rust: BTreeSet<String> = Status::REVISIONS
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
    let ok = json!({
        "schema_version": 1,
        "status": "ok",
        "revisions": [revision(OLDER, 2, 1, "2026-11-29T02:54:07.224467000Z", "2026-11-29T02:54:07.224468000Z")],
    });
    let validator = jsonschema::validator_for(&schema()).unwrap();
    assert!(validator.is_valid(&ok));
    let broken: [(&str, Value); 8] = [
        (
            "/revisions/0/first_seen",
            json!("2026-11-29T02:54:07.224467Z"),
        ),
        (
            "/revisions/0/last_seen",
            json!("2026-11-29 02:54:07.224467000"),
        ),
        ("/revisions/0/revision", json!("not a hash")),
        ("/revisions/0/observed", json!(0)),
        ("/revisions/0/http_5xx", json!(-1)),
        ("/revisions", json!(null)),
        ("/status", json!("pass")),
        ("/schema_version", json!(2)),
    ];
    for (pointer, value) in broken {
        let mut output = ok.clone();
        *output.pointer_mut(pointer).unwrap() = value;
        assert!(!validator.is_valid(&output), "{pointer} accepted: {output}");
    }
    let mut extra = ok.clone();
    extra["error"] = json!("boom");
    assert!(!validator.is_valid(&extra), "{extra}");
}

fn other_command_args(imbh_url: &str) -> Vec<Vec<String>> {
    let common = ["--imbh-url", imbh_url, "--timeout", "1s"];
    let mut commands: Vec<Vec<&str>> = vec![
        vec![
            "revisions",
            "--namespace",
            "demo",
            "--deployment",
            "checkout",
        ],
        vec!["doctor", "--namespace", "demo", "--deployment", "checkout"],
        vec!["trace", "4bf92f3577b34da6a3ce929d0e0e4736"],
        vec![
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
            OLDER,
            "--candidate",
            NEWER,
            "--expected-per-revision",
            "1",
        ],
    ];
    for command in &mut commands {
        command.extend(common);
    }
    commands
        .into_iter()
        .map(|command| command.into_iter().map(String::from).collect())
        .collect()
}

#[test]
fn without_the_cluster_mode_no_command_connects_to_the_kubernetes_api() {
    let imbh = FakeImbh::serving(Vec::new());
    let api = Listener::counting();
    let config = kubeconfig("mode-off", &[("fake", &api.url)], "fake");
    let config = config.to_str().unwrap();
    let port = api.port.to_string();
    let reachable = [
        ("KUBECONFIG", config),
        ("KUBERNETES_SERVICE_HOST", "127.0.0.1"),
        ("KUBERNETES_SERVICE_PORT", port.as_str()),
    ];
    for switch in [None, Some("0"), Some("false"), Some("")] {
        let mut vars = reachable.to_vec();
        vars.extend(switch.map(|value| ("REVGATE_CLUSTER", value)));
        for args in other_command_args(&imbh.url) {
            let output = run_with_env(&args, &vars);
            assert!(
                matches!(output.status.code(), Some(0 | 1 | 3 | 6)),
                "{switch:?} {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
    assert!(imbh.request_count() >= 16, "{}", imbh.request_count());
    assert_eq!(api.connections(), 0);
}

#[cfg(not(feature = "kubernetes"))]
#[test]
fn without_kubernetes_support_the_cluster_mode_is_an_argument_error_with_exit_2() {
    let imbh = FakeImbh::serving(Vec::new());
    let api = Listener::counting();
    let config = kubeconfig("no-support", &[("fake", &api.url)], "fake");
    let config = config.to_str().unwrap();
    let mut cluster = base_args(Some(&imbh.url));
    cluster.push("--cluster".to_owned());
    let cases = [
        (cluster.clone(), None),
        (with(cluster, "--kube-context", "fake"), None),
        (base_args(Some(&imbh.url)), Some("1")),
        (base_args(Some(&imbh.url)), Some("true")),
    ];
    for (args, switch) in cases {
        let mut vars = vec![("KUBECONFIG", config)];
        vars.extend(switch.map(|value| ("REVGATE_CLUSTER", value)));
        let output = run_with_env(&args, &vars);
        assert_eq!(output.status.code(), Some(2), "{args:?} {switch:?}");
        assert!(output.stdout.is_empty(), "{args:?} {switch:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("no Kubernetes support"), "{stderr}");
    }
    assert_eq!(imbh.request_count(), 0);
    assert_eq!(api.connections(), 0);
}

#[test]
fn the_kube_context_needs_the_cluster_mode_even_when_revgate_cluster_is_false() {
    let imbh = FakeImbh::serving(Vec::new());
    let args = with(base_args(Some(&imbh.url)), "--kube-context", "kind-demo");
    for switch in ["0", "false", ""] {
        let output = run_with_env(&args, &[("REVGATE_CLUSTER", switch)]);
        assert_eq!(output.status.code(), Some(2), "{switch:?}");
        assert!(output.stdout.is_empty(), "{switch:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("--kube-context needs --cluster"),
            "{stderr}"
        );
    }
    assert_eq!(imbh.request_count(), 0);
}

mod text {
    use super::*;
    use common::{assert_rate, next_commands, row, text_stdout, with_output};

    fn both(args: &[String]) -> (Output, Value, String) {
        let json = run(&with_output(args, "json"));
        let text = run(&with_output(args, "text"));
        assert_eq!(text.status.code(), json.status.code());
        (text.clone(), json_stdout(&json), text_stdout(&text))
    }

    #[test]
    fn the_revisions_are_a_table_of_the_json_values_and_fill_the_compare_command() {
        let mut spans = rows(NEWER, 100, NEWER_START, |i| i < 7);
        spans.extend(rows(OLDER, 80, OLDER_START, |_| false));
        let imbh = FakeImbh::serving(spans);
        let args = with(
            with(base_args(Some(&imbh.url)), "--run-id", "smoke-42"),
            "--route",
            "GET /checkout",
        );

        let (output, json, text) = both(&args);

        assert_eq!(output.status.code(), Some(0));
        assert!(
            text.starts_with("OK  2 revisions served spans, oldest first\n"),
            "{text}"
        );
        let revisions = json["revisions"].as_array().unwrap();
        let mut at = Vec::new();
        for revision in revisions {
            let name = revision["revision"].as_str().unwrap();
            let words = row(&text, name);
            assert_eq!(words.len(), 6, "{words:?}");
            assert_eq!(words[1], revision["observed"].to_string());
            assert_eq!(words[2], revision["http_5xx"].to_string());
            assert_rate(words[3], &revision["http_5xx"], &revision["observed"]);
            assert_eq!(words[4], revision["first_seen"].as_str().unwrap());
            assert_eq!(words[5], revision["last_seen"].as_str().unwrap());
            at.push(text.find(&format!("\n  {name} ")).unwrap());
        }
        assert!(at.is_sorted(), "{text}");
        assert_eq!(
            next_commands(&text),
            [format!(
                "revgate compare --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout' --baseline {} --candidate {} --expected-per-revision 80 --imbh-url {}",
                revisions[0]["revision"].as_str().unwrap(),
                revisions[1]["revision"].as_str().unwrap(),
                imbh.url
            )]
        );
    }

    #[test]
    fn no_revision_suggests_the_doctor_command_with_the_same_filters() {
        let imbh = FakeImbh::serving(Vec::new());

        let (output, _, text) = both(&with(base_args(Some(&imbh.url)), "--store", "imbh"));

        assert_eq!(output.status.code(), Some(0));
        assert_eq!(
            text,
            format!(
                "OK  no revision served a matching span\n\nnext\n  revgate doctor --namespace demo --deployment checkout --store imbh --imbh-url {}\n",
                imbh.url
            )
        );
    }
}
