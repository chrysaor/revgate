#![cfg(feature = "kubernetes")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use common::{FakeImbh, Listener, kubeconfig, run_with_env};
use revgate::report::REVISIONS_SCHEMA;
use serde_json::{Value, json};

const OLDER: &str = "75bc9649b6";
const NEWER: &str = "64b8d95f77";
const IDLE: &str = "5d4f8c7b9a";
const UID: &str = "8f4c2a1e-0b7d-4c3e-9a5f-1d2e3f4a5b6c";
const DEPLOYMENT_PATH: &str = "GET /apis/apps/v1/namespaces/demo/deployments/checkout ";
const REPLICA_SETS_PATH: &str =
    "GET /apis/apps/v1/namespaces/demo/replicasets?&labelSelector=app%3Dcheckout ";

fn span(revision: &str, index: usize, http_status: f64, start_ns: i64) -> Value {
    let prefix = if revision == OLDER { 0xa } else { 0xb };
    json!({
        "trace_id": format!("{prefix:x}{index:031x}"),
        "span_id": format!("{index:016x}"),
        "revision": revision,
        "http_status": http_status,
        "start_ns": start_ns,
    })
}

fn imbh() -> FakeImbh {
    FakeImbh::serving(vec![
        span(OLDER, 0, 200.0, 1_795_920_847_000_000_000),
        span(OLDER, 1, 500.0, 1_795_920_848_000_000_000),
        span(NEWER, 2, 200.0, 1_795_920_907_000_000_000),
    ])
}

fn deployment() -> Value {
    json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {"name": "checkout", "namespace": "demo", "uid": UID},
        "spec": {"selector": {"matchLabels": {"app": "checkout"}}, "template": {}},
    })
}

fn replica_set(
    hash: &str,
    revision: &str,
    replicas: i32,
    ready: Option<i32>,
    owner: &str,
) -> Value {
    let mut status = json!({"replicas": replicas});
    if let Some(ready) = ready {
        status["readyReplicas"] = json!(ready);
    }
    json!({
        "metadata": {
            "name": format!("checkout-{hash}"),
            "namespace": "demo",
            "labels": {"app": "checkout", "pod-template-hash": hash},
            "annotations": {"deployment.kubernetes.io/revision": revision},
            "ownerReferences": [{
                "apiVersion": "apps/v1",
                "kind": "Deployment",
                "name": "checkout",
                "uid": owner,
                "controller": true,
                "blockOwnerDeletion": true,
            }],
        },
        "spec": {"replicas": replicas, "selector": {"matchLabels": {"app": "checkout", "pod-template-hash": hash}}},
        "status": status,
    })
}

fn replica_set_list(items: Vec<Value>) -> Value {
    json!({
        "apiVersion": "apps/v1",
        "kind": "ReplicaSetList",
        "metadata": {"resourceVersion": "4242"},
        "items": items,
    })
}

fn api_status(code: u16, reason: &str, message: &str) -> (u16, String) {
    (
        code,
        json!({
            "apiVersion": "v1",
            "kind": "Status",
            "metadata": {},
            "status": "Failure",
            "message": message,
            "reason": reason,
            "code": code,
        })
        .to_string(),
    )
}

fn api(deployment: Option<Value>, replica_sets: Value) -> FakeImbh {
    FakeImbh::routing(move |request_line| {
        if request_line.starts_with(DEPLOYMENT_PATH) {
            match &deployment {
                Some(found) => (200, found.to_string()),
                None => api_status(404, "NotFound", "deployments.apps \"checkout\" not found"),
            }
        } else if request_line.starts_with(REPLICA_SETS_PATH) {
            (200, replica_sets.to_string())
        } else {
            api_status(
                404,
                "NotFound",
                "the server could not find the requested resource",
            )
        }
    })
}

fn rollout() -> Value {
    replica_set_list(vec![
        replica_set(IDLE, "3", 1, None, UID),
        replica_set(NEWER, "2", 2, Some(1), UID),
        replica_set(OLDER, "1", 0, None, UID),
        replica_set(
            "9a8b7c6d5e",
            "7",
            3,
            Some(3),
            "0d9c8b7a-0000-4000-8000-000000000000",
        ),
    ])
}

fn args(imbh: &FakeImbh, extra: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = [
        "revisions",
        "--imbh-url",
        &imbh.url,
        "--namespace",
        "demo",
        "--deployment",
        "checkout",
        "--timeout",
        "10s",
    ]
    .map(String::from)
    .to_vec();
    args.extend(extra.iter().map(|a| (*a).to_owned()));
    args
}

fn run(args: &[String], kubeconfig: &Path, vars: &[(&str, &str)]) -> Output {
    let path = kubeconfig.to_str().unwrap().to_owned();
    let mut all = vec![("KUBECONFIG", path.as_str())];
    all.extend_from_slice(vars);
    run_with_env(args, &all)
}

fn json_stdout(output: &Output) -> Value {
    common::json_stdout(output, &serde_json::from_str(REVISIONS_SCHEMA).unwrap())
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_cluster_failed(output: &Output, needle: &str) {
    assert_eq!(output.status.code(), Some(7), "stderr: {}", stderr(output));
    let report = json_stdout(output);
    assert_eq!(report["status"], "cluster_failed");
    let error = report["error"].as_str().unwrap();
    assert!(error.contains(needle), "{error}");
}

#[test]
fn the_cluster_mode_adds_each_replica_set_and_lists_the_ones_without_spans() {
    let imbh = imbh();
    let api = api(Some(deployment()), rollout());
    let config = kubeconfig("cluster-rollout", &[("fake", &api.url)], "fake");

    let output = run(&args(&imbh, &["--cluster"]), &config, &[]);

    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(
        json_stdout(&output),
        json!({
            "schema_version": 1,
            "status": "ok",
            "revisions": [
                {
                    "revision": OLDER, "observed": 2, "http_5xx": 1,
                    "first_seen": "2026-11-29T02:54:07.000000000Z", "last_seen": "2026-11-29T02:54:08.000000000Z",
                    "replica_set": {"revision": 1, "replicas": 0, "ready_replicas": 0},
                },
                {
                    "revision": NEWER, "observed": 1, "http_5xx": 0,
                    "first_seen": "2026-11-29T02:55:07.000000000Z", "last_seen": "2026-11-29T02:55:07.000000000Z",
                    "replica_set": {"revision": 2, "replicas": 2, "ready_replicas": 1},
                },
            ],
            "without_spans": [
                {"revision": IDLE, "replica_set": {"revision": 3, "replicas": 1, "ready_replicas": 0}},
            ],
        })
    );
    let requests = api.request_lines();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(requests[0].starts_with(DEPLOYMENT_PATH), "{requests:?}");
    assert!(requests[1].starts_with(REPLICA_SETS_PATH), "{requests:?}");
    assert_eq!(imbh.request_count(), 1);
}

#[test]
fn a_revision_whose_replica_set_is_gone_has_a_null_replica_set() {
    let imbh = imbh();
    let api = api(
        Some(deployment()),
        replica_set_list(vec![replica_set(NEWER, "2", 2, Some(2), UID)]),
    );
    let config = kubeconfig("cluster-gone", &[("fake", &api.url)], "fake");

    let output = run(&args(&imbh, &["--cluster"]), &config, &[]);

    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    let report = json_stdout(&output);
    assert_eq!(report["revisions"][0]["revision"], OLDER);
    assert_eq!(report["revisions"][0]["replica_set"], Value::Null);
    assert_eq!(
        report["revisions"][1]["replica_set"],
        json!({"revision": 2, "replicas": 2, "ready_replicas": 2})
    );
    assert_eq!(report["without_spans"], json!([]));
}

#[test]
fn revgate_cluster_turns_the_mode_on_unless_it_is_false() {
    let imbh = imbh();
    let api = api(Some(deployment()), rollout());
    let config = kubeconfig("cluster-env", &[("fake", &api.url)], "fake");
    for value in ["1", "true", "yes"] {
        let output = run(&args(&imbh, &[]), &config, &[("REVGATE_CLUSTER", value)]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{value}: {}",
            stderr(&output)
        );
        assert!(
            json_stdout(&output).get("without_spans").is_some(),
            "{value}"
        );
    }
    assert_eq!(api.request_count(), 6);
    for value in ["0", "false", "no", "off"] {
        let output = run(&args(&imbh, &[]), &config, &[("REVGATE_CLUSTER", value)]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{value}: {}",
            stderr(&output)
        );
        assert!(
            json_stdout(&output).get("without_spans").is_none(),
            "{value}"
        );
    }
    assert_eq!(api.request_count(), 6);
}

#[test]
fn the_kube_context_selects_another_cluster_of_the_kubeconfig() {
    let imbh = imbh();
    let unused = Listener::counting();
    let api = api(Some(deployment()), rollout());
    let config = kubeconfig(
        "cluster-context",
        &[("current", &unused.url), ("other", &api.url)],
        "current",
    );

    let output = run(
        &args(&imbh, &["--cluster", "--kube-context", "other"]),
        &config,
        &[],
    );

    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(api.request_count(), 2);
    assert_eq!(unused.connections(), 0);

    let missing = run(
        &args(&imbh, &["--cluster", "--kube-context", "absent"]),
        &config,
        &[],
    );
    assert_cluster_failed(&missing, "absent");
    assert_eq!(unused.connections(), 0);
}

#[test]
fn the_message_of_the_api_server_reaches_stderr_and_the_report_without_a_hidden_character() {
    let imbh = imbh();
    let api = FakeImbh::routing(|_| {
        api_status(
            403,
            "Forbidden\n::error::reason",
            "denied\n::error::forged\u{1b}[31m\u{202e}",
        )
    });
    let config = kubeconfig("cluster-hidden", &[("fake", &api.url)], "fake");

    let output = run(&args(&imbh, &["--cluster"]), &config, &[]);

    assert_eq!(output.status.code(), Some(7));
    let stderr = String::from_utf8(output.stderr.clone()).unwrap();
    assert!(stderr.contains("::error::forged"), "{stderr:?}");
    assert!(!stderr.chars().any(common::is_hidden), "{stderr:?}");
    assert!(
        stderr.lines().all(|line| line.starts_with("revgate: ")),
        "{stderr:?}"
    );
    assert_eq!(
        json_stdout(&output)["error"],
        "cannot read Deployment checkout in namespace demo: the API server answered 403 Forbidden\u{fffd}::error::reason: denied\u{fffd}::error::forged\u{fffd}[31m\u{fffd}"
    );
}

#[test]
fn a_deployment_that_does_not_exist_is_cluster_failed_with_exit_7() {
    let imbh = imbh();
    let api = api(None, rollout());
    let config = kubeconfig("cluster-missing", &[("fake", &api.url)], "fake");

    let output = run(&args(&imbh, &["--cluster"]), &config, &[]);

    assert_cluster_failed(&output, "Deployment checkout in namespace demo");
    assert_eq!(
        json_stdout(&output)["error"],
        "cannot read Deployment checkout in namespace demo: the API server answered 404 NotFound: deployments.apps \"checkout\" not found"
    );
    assert_eq!(api.request_count(), 1);
}

#[test]
fn a_forbidden_list_is_cluster_failed_with_exit_7() {
    let imbh = imbh();
    let api = FakeImbh::routing(|request_line| {
        if request_line.starts_with(DEPLOYMENT_PATH) {
            (200, deployment().to_string())
        } else {
            api_status(
                403,
                "Forbidden",
                "replicasets.apps is forbidden: User \"tester\" cannot list resource \"replicasets\"",
            )
        }
    });
    let config = kubeconfig("cluster-forbidden", &[("fake", &api.url)], "fake");

    let output = run(&args(&imbh, &["--cluster"]), &config, &[]);

    assert_eq!(
        json_stdout(&output)["error"],
        "cannot list the ReplicaSets in namespace demo: the API server answered 403 Forbidden: replicasets.apps is forbidden: User \"tester\" cannot list resource \"replicasets\""
    );
    assert_cluster_failed(&output, "cannot list the ReplicaSets in namespace demo");
}

#[test]
fn a_replica_set_that_cannot_be_read_is_cluster_failed_and_named() {
    let imbh = imbh();
    let api = api(
        Some(deployment()),
        replica_set_list(vec![
            replica_set(NEWER, "2", 2, Some(2), UID),
            replica_set(OLDER, "one", 0, None, UID),
        ]),
    );
    let config = kubeconfig("cluster-malformed", &[("fake", &api.url)], "fake");

    let output = run(&args(&imbh, &["--cluster"]), &config, &[]);

    assert_cluster_failed(&output, &format!("ReplicaSet checkout-{OLDER}"));
}

#[test]
fn an_unreachable_api_server_is_cluster_failed_with_exit_7() {
    let imbh = imbh();
    let closed = Listener::counting();
    let config = kubeconfig("cluster-unreachable", &[("fake", &closed.url)], "fake");

    let output = run(&args(&imbh, &["--cluster"]), &config, &[]);

    assert_cluster_failed(&output, "Deployment checkout");
    assert!(closed.connections() >= 1);
}

#[test]
fn a_failed_imbh_query_is_exit_4_and_contacts_no_api_server() {
    let imbh = FakeImbh::start(|_| (500, "{\"error\":\"boom\"}".to_owned()));
    let api = Listener::counting();
    let config = kubeconfig("cluster-imbh-down", &[("fake", &api.url)], "fake");

    let output = run(&args(&imbh, &["--cluster"]), &config, &[]);

    assert_eq!(output.status.code(), Some(4));
    assert_eq!(json_stdout(&output)["status"], "query_failed");
    assert_eq!(api.connections(), 0);
}

fn silent_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let held: Arc<Mutex<Vec<TcpStream>>> = Arc::new(Mutex::new(Vec::new()));
    thread::spawn(move || {
        for stream in listener.incoming() {
            held.lock().unwrap().push(stream.unwrap());
        }
    });
    url
}

fn assert_ends_within(timeout: Duration, args: &[String], config: &Path) {
    common::warm_up();
    let started = Instant::now();
    let output = run(args, config, &[]);
    let elapsed = started.elapsed();
    assert_cluster_failed(&output, "did not answer within the timeout");
    assert!(elapsed < timeout, "took {elapsed:?}");
}

#[test]
fn an_api_server_that_never_answers_still_ends_within_the_timeout() {
    let imbh = imbh();
    let url = silent_server();
    let config = kubeconfig("cluster-silent", &[("fake", &url)], "fake");
    let args: Vec<String> = args(&imbh, &["--cluster"])
        .into_iter()
        .map(|a| if a == "10s" { "2s".to_owned() } else { a })
        .collect();

    assert_ends_within(Duration::from_secs(2), &args, &config);
}

fn exec_kubeconfig(name: &str, server: &str) -> PathBuf {
    let text = format!(
        "apiVersion: v1\nkind: Config\nclusters:\n  - name: fake\n    cluster:\n      server: {server}\n\
         users:\n  - name: plugin\n    user:\n      exec:\n        apiVersion: client.authentication.k8s.io/v1\n\
         \x20       command: sleep\n        args: [\"30\"]\n        interactiveMode: Never\n\
         contexts:\n  - name: fake\n    context:\n      cluster: fake\n      user: plugin\ncurrent-context: fake\n"
    );
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.kubeconfig"));
    fs::write(&path, text).unwrap();
    path
}

#[test]
fn a_credential_plugin_that_never_ends_still_ends_within_the_timeout() {
    let imbh = imbh();
    let api = Listener::counting();
    let config = exec_kubeconfig("cluster-exec", &api.url);
    let args: Vec<String> = args(&imbh, &["--cluster"])
        .into_iter()
        .map(|a| if a == "10s" { "2s".to_owned() } else { a })
        .collect();

    assert_ends_within(Duration::from_secs(2), &args, &config);
    assert_eq!(api.connections(), 0);
}

mod text {
    use super::*;
    use common::{field, row, text_stdout, with_output};

    #[test]
    fn the_replica_sets_and_those_without_spans_are_the_json_values() {
        let imbh = imbh();
        let api = api(Some(deployment()), rollout());
        let config = kubeconfig("cluster-text", &[("fake", &api.url)], "fake");
        let args = args(&imbh, &["--cluster"]);

        let json = json_stdout(&run(&with_output(&args, "json"), &config, &[]));
        let output = run(&with_output(&args, "text"), &config, &[]);
        let text = text_stdout(&output);

        assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
        for revision in json["revisions"].as_array().unwrap() {
            let words = row(&text, revision["revision"].as_str().unwrap());
            let set = &revision["replica_set"];
            assert_eq!(
                words[6..],
                [
                    set["revision"].to_string(),
                    format!("{}/{}", set["ready_replicas"], set["replicas"])
                ]
            );
        }
        for revision in json["without_spans"].as_array().unwrap() {
            let words = row(&text, revision["revision"].as_str().unwrap());
            let set = &revision["replica_set"];
            assert_eq!(
                words[1..],
                [
                    set["revision"].to_string(),
                    format!("{}/{}", set["ready_replicas"], set["replicas"])
                ]
            );
        }
        assert!(text.contains("\n  without spans\n"), "{text}");
    }

    #[test]
    fn a_cluster_failure_shows_its_error_with_exit_7() {
        let imbh = imbh();
        let api = api(None, rollout());
        let config = kubeconfig("cluster-text-missing", &[("fake", &api.url)], "fake");
        let args = args(&imbh, &["--cluster", "--output", "text"]);

        let output = run(&args, &config, &[]);

        assert_eq!(output.status.code(), Some(7));
        let text = text_stdout(&output);
        assert!(text.starts_with("CLUSTER FAILED  "), "{text}");
        assert!(
            field(&text, "error")
                .unwrap()
                .starts_with("cannot read Deployment checkout in namespace demo"),
            "{text}"
        );
    }
}

mod compare {
    use super::*;
    use revgate::report::COMPARE_SCHEMA;

    const ROUTE: &str = "GET /checkout";

    fn deployment_at(revision: &str) -> Value {
        let mut found = deployment();
        found["metadata"]["annotations"] = json!({"deployment.kubernetes.io/revision": revision});
        found
    }

    fn rows(revision: &str, count: usize, failing: usize) -> Vec<Value> {
        let prefix = revision.as_bytes()[0];
        (0..count)
            .map(|i| {
                json!({
                    "trace_id": format!("{prefix:02x}{i:030x}"),
                    "span_id": format!("{i:016x}"),
                    "route": ROUTE,
                    "revision": revision,
                    "http_status": if i < failing { 500.0 } else { 200.0 },
                })
            })
            .collect()
    }

    fn store(baseline: &str, candidate: &str) -> FakeImbh {
        let mut spans = rows(baseline, 10, 0);
        spans.extend(rows(candidate, 10, 0));
        FakeImbh::serving(spans)
    }

    fn paused() -> Value {
        replica_set_list(vec![
            replica_set(IDLE, "3", 1, Some(1), UID),
            replica_set(NEWER, "2", 2, Some(2), UID),
            replica_set(OLDER, "1", 0, None, UID),
        ])
    }

    fn compare(imbh: &FakeImbh, extra: &[&str]) -> Vec<String> {
        let mut args: Vec<String> = [
            "compare",
            "--imbh-url",
            &imbh.url,
            "--namespace",
            "demo",
            "--deployment",
            "checkout",
            "--run-id",
            "smoke-42",
            "--route",
            ROUTE,
            "--expected-per-revision",
            "10",
            "--timeout",
            "10s",
            "--output",
            "json",
        ]
        .map(String::from)
        .to_vec();
        args.extend(extra.iter().map(|a| (*a).to_owned()));
        args
    }

    fn report(output: &Output) -> Value {
        common::json_stdout(output, &serde_json::from_str(COMPARE_SCHEMA).unwrap())
    }

    fn assert_cluster_failed(output: &Output, needle: &str) {
        assert_eq!(output.status.code(), Some(7), "stderr: {}", stderr(output));
        let found = report(output);
        assert_eq!(found["status"], "cluster_failed");
        let error = found["error"].as_str().unwrap();
        assert!(error.contains(needle), "{error}");
        assert!(stderr(output).contains(needle), "{}", stderr(output));
    }

    #[test]
    fn the_cluster_mode_compares_the_revisions_of_the_rollout_in_progress() {
        let imbh = store(NEWER, IDLE);
        let api = api(Some(deployment_at("3")), paused());
        let config = kubeconfig("compare-rollout", &[("fake", &api.url)], "fake");

        let output = run(&compare(&imbh, &["--cluster"]), &config, &[]);

        assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
        let found = report(&output);
        assert_eq!(found["status"], "pass");
        assert_eq!(found["baseline"]["revision"], NEWER);
        assert_eq!(found["candidate"]["revision"], IDLE);
        assert_eq!(
            found["cluster"],
            json!({
                "chose_revisions": true,
                "baseline": {"revision": 2, "replicas": 2, "ready_replicas": 2},
                "candidate": {"revision": 3, "replicas": 1, "ready_replicas": 1},
            })
        );
        let sql = imbh.first_sql();
        assert!(sql.contains(&format!("'{NEWER}'")), "{sql}");
        assert!(sql.contains(&format!("'{IDLE}'")), "{sql}");
        assert!(!sql.contains(OLDER), "{sql}");
        assert_eq!(api.request_count(), 2);
        assert!(
            stderr(&output).contains(&format!(
                "revgate: the rollout of Deployment checkout is at revision 3: baseline {NEWER}, candidate {IDLE}"
            )),
            "{}",
            stderr(&output)
        );
    }

    #[test]
    fn the_baseline_is_the_highest_lower_revision_that_still_wants_pods() {
        let imbh = store(OLDER, IDLE);
        let api = api(
            Some(deployment_at("5")),
            replica_set_list(vec![
                replica_set(IDLE, "5", 1, Some(0), UID),
                replica_set(NEWER, "4", 0, None, UID),
                replica_set(OLDER, "2", 3, Some(3), UID),
                replica_set("9a8b7c6d5e", "1", 1, Some(1), UID),
            ]),
        );
        let config = kubeconfig("compare-baseline", &[("fake", &api.url)], "fake");

        let output = run(&compare(&imbh, &["--cluster"]), &config, &[]);

        assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
        let found = report(&output);
        assert_eq!(found["baseline"]["revision"], OLDER);
        assert_eq!(found["candidate"]["revision"], IDLE);
        assert_eq!(
            found["cluster"]["candidate"],
            json!({"revision": 5, "replicas": 1, "ready_replicas": 0})
        );
    }

    #[test]
    fn a_finished_rollout_fails_before_the_store_is_asked() {
        let imbh = store(NEWER, IDLE);
        let api = api(
            Some(deployment_at("2")),
            replica_set_list(vec![
                replica_set(NEWER, "2", 2, Some(2), UID),
                replica_set(OLDER, "1", 0, None, UID),
            ]),
        );
        let config = kubeconfig("compare-finished", &[("fake", &api.url)], "fake");

        let output = run(&compare(&imbh, &["--cluster"]), &config, &[]);

        assert_cluster_failed(
            &output,
            "no rollout is in progress: no ReplicaSet of Deployment checkout below revision 2 has replicas",
        );
        assert_eq!(imbh.request_count(), 0);
    }

    #[test]
    fn a_deployment_without_a_replica_set_of_its_revision_fails() {
        let imbh = store(NEWER, IDLE);
        let api = api(Some(deployment_at("4")), paused());
        let config = kubeconfig("compare-no-candidate", &[("fake", &api.url)], "fake");

        let output = run(&compare(&imbh, &["--cluster"]), &config, &[]);

        assert_cluster_failed(
            &output,
            "Deployment checkout has no ReplicaSet of its revision 4",
        );
        assert_eq!(imbh.request_count(), 0);
    }

    #[test]
    fn a_deployment_without_a_revision_number_fails() {
        for annotations in [
            json!({}),
            json!({"deployment.kubernetes.io/revision": "two"}),
        ] {
            let imbh = store(NEWER, IDLE);
            let mut found = deployment();
            found["metadata"]["annotations"] = annotations.clone();
            let api = api(Some(found), paused());
            let config = kubeconfig("compare-no-revision", &[("fake", &api.url)], "fake");

            let output = run(&compare(&imbh, &["--cluster"]), &config, &[]);

            assert_cluster_failed(
                &output,
                "Deployment checkout has no annotation deployment.kubernetes.io/revision that is a whole number above 0",
            );
            assert_eq!(imbh.request_count(), 0, "{annotations}");
        }
    }

    #[test]
    fn revisions_given_on_the_command_line_win_and_gain_their_replica_sets() {
        let imbh = store(OLDER, "1a2b3c4d5e");
        let api = api(Some(deployment_at("3")), paused());
        let config = kubeconfig("compare-given", &[("fake", &api.url)], "fake");

        let output = run(
            &compare(
                &imbh,
                &[
                    "--cluster",
                    "--baseline",
                    OLDER,
                    "--candidate",
                    "1a2b3c4d5e",
                ],
            ),
            &config,
            &[],
        );

        assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
        assert_eq!(
            report(&output)["cluster"],
            json!({
                "chose_revisions": false,
                "baseline": {"revision": 1, "replicas": 0, "ready_replicas": 0},
                "candidate": null,
            })
        );
    }

    #[test]
    fn without_the_cluster_mode_the_report_has_no_cluster_and_the_api_is_not_asked() {
        let imbh = store(NEWER, IDLE);
        let api = api(Some(deployment_at("3")), paused());
        let config = kubeconfig("compare-off", &[("fake", &api.url)], "fake");

        let output = run(
            &compare(&imbh, &["--baseline", NEWER, "--candidate", IDLE]),
            &config,
            &[("REVGATE_CLUSTER", "0")],
        );

        assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
        assert!(report(&output).get("cluster").is_none());
        assert_eq!(api.request_count(), 0);
    }

    #[test]
    fn the_text_names_the_replica_set_of_each_side() {
        let imbh = store(NEWER, IDLE);
        let api = api(Some(deployment_at("3")), paused());
        let config = kubeconfig("compare-text", &[("fake", &api.url)], "fake");
        let mut args = compare(&imbh, &["--cluster"]);
        let at = args.iter().position(|a| a == "json").unwrap();
        args[at] = "text".to_owned();

        let output = run(&args, &config, &[]);

        assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
        let text = common::text_stdout(&output);
        assert_eq!(
            common::field(&text, "cluster"),
            Some("revisions of the rollout in progress"),
            "{text}"
        );
        assert_eq!(
            common::field(&text, "replica sets"),
            Some("baseline revision 2, 2 of 2 ready; candidate revision 3, 1 of 1 ready"),
            "{text}"
        );
    }

    #[test]
    fn baseline_and_candidate_go_together_and_are_required_without_the_cluster_mode() {
        let imbh = store(NEWER, IDLE);
        let api = api(Some(deployment_at("3")), paused());
        let config = kubeconfig("compare-args", &[("fake", &api.url)], "fake");
        for (extra, needle) in [
            (
                vec!["--cluster", "--baseline", NEWER],
                "--baseline and --candidate go together",
            ),
            (
                vec!["--cluster", "--candidate", IDLE],
                "--baseline and --candidate go together",
            ),
            (
                vec!["--baseline", NEWER],
                "--baseline and --candidate go together",
            ),
            (
                vec![],
                "--baseline and --candidate are required without --cluster",
            ),
        ] {
            let output = run(&compare(&imbh, &extra), &config, &[]);
            assert_eq!(output.status.code(), Some(2), "{extra:?}");
            assert!(
                stderr(&output).contains(needle),
                "{extra:?}: {}",
                stderr(&output)
            );
        }
        assert_eq!(imbh.request_count(), 0);
        assert_eq!(api.request_count(), 0);
    }
    #[test]
    fn an_api_server_that_never_answers_ends_compare_within_the_timeout() {
        let imbh = store(NEWER, IDLE);
        let url = silent_server();
        let config = kubeconfig("compare-silent", &[("fake", &url)], "fake");
        let args: Vec<String> = compare(&imbh, &["--cluster"])
            .into_iter()
            .map(|a| if a == "10s" { "2s".to_owned() } else { a })
            .collect();

        common::warm_up();
        let started = Instant::now();
        let output = run(&args, &config, &[]);
        let elapsed = started.elapsed();

        assert_cluster_failed(&output, "did not answer within the timeout");
        assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
        assert_eq!(imbh.request_count(), 0);
    }

    #[test]
    fn the_kube_context_of_compare_needs_the_cluster_mode() {
        let imbh = store(NEWER, IDLE);
        let api = api(Some(deployment_at("3")), paused());
        let config = kubeconfig("compare-context-alone", &[("fake", &api.url)], "fake");

        let output = run(
            &compare(
                &imbh,
                &[
                    "--baseline",
                    NEWER,
                    "--candidate",
                    IDLE,
                    "--kube-context",
                    "fake",
                ],
            ),
            &config,
            &[],
        );

        assert_eq!(output.status.code(), Some(2), "stderr: {}", stderr(&output));
        assert!(
            stderr(&output).contains("--kube-context needs --cluster or REVGATE_CLUSTER"),
            "{}",
            stderr(&output)
        );
        assert_eq!(api.request_count(), 0);
        assert_eq!(imbh.request_count(), 0);
    }

    #[test]
    fn a_compare_of_several_routes_adds_the_replica_sets_once() {
        let mut spans = Vec::new();
        for route in [ROUTE, "GET /health"] {
            for revision in [NEWER, IDLE] {
                spans.extend(rows(revision, 10, 0).into_iter().map(|mut row| {
                    row["route"] = json!(route);
                    let id = row["trace_id"].as_str().unwrap().to_owned();
                    let tag = if route == ROUTE { "0" } else { "1" };
                    row["trace_id"] = json!(format!("{tag}{}", &id[1..]));
                    row
                }));
            }
        }
        let imbh = FakeImbh::serving(spans);
        let api = api(Some(deployment_at("3")), paused());
        let config = kubeconfig("compare-routes", &[("fake", &api.url)], "fake");

        let output = run(
            &compare(&imbh, &["--cluster", "--route", "GET /health"]),
            &config,
            &[],
        );

        assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
        let found = report(&output);
        assert_eq!(found["routes"].as_array().unwrap().len(), 2);
        assert_eq!(
            found["cluster"],
            json!({
                "chose_revisions": true,
                "baseline": {"revision": 2, "replicas": 2, "ready_replicas": 2},
                "candidate": {"revision": 3, "replicas": 1, "ready_replicas": 1},
            })
        );
    }
}
