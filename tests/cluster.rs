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
