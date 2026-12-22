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
            "uid": format!("uid-{hash}"),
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

mod gate {
    use super::*;
    use revgate::report::COMPARE_SCHEMA;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const ROUTE: &str = "GET /checkout";
    const DEPLOYMENT_PUT: &str = "PUT /apis/apps/v1/namespaces/demo/deployments/checkout";

    fn template(hash: Option<&str>, image: &str) -> Value {
        let mut labels = json!({"app": "checkout"});
        if let Some(hash) = hash {
            labels["pod-template-hash"] = json!(hash);
        }
        json!({
            "metadata": {"labels": labels},
            "spec": {"containers": [{"name": "checkout", "image": image}]},
        })
    }

    fn paused_deployment(generation: i64) -> Value {
        let mut found = deployment();
        found["metadata"]["annotations"] = json!({"deployment.kubernetes.io/revision": "3"});
        found["metadata"]["generation"] = json!(generation);
        found["metadata"]["resourceVersion"] = json!("777");
        found["spec"]["paused"] = json!(true);
        found["spec"]["template"] = template(None, "checkout:2.0");
        found
    }

    fn with_template(mut replica_set: Value, image: &str) -> Value {
        let hash = replica_set["metadata"]["labels"]["pod-template-hash"]
            .as_str()
            .unwrap()
            .to_owned();
        replica_set["spec"]["template"] = template(Some(&hash), image);
        replica_set
    }

    fn rollout() -> Value {
        replica_set_list(vec![
            with_template(replica_set(IDLE, "3", 1, Some(1), UID), "checkout:2.0"),
            with_template(replica_set(NEWER, "2", 2, Some(2), UID), "checkout:1.0"),
            with_template(replica_set(OLDER, "1", 0, None, UID), "checkout:0.9"),
        ])
    }

    fn cluster(generations: &[i64], put: (u16, &'static str)) -> FakeImbh {
        let generations = generations.to_vec();
        let reads = AtomicUsize::new(0);
        let replica_sets = rollout();
        FakeImbh::routing(move |request_line| {
            if request_line.starts_with(DEPLOYMENT_PATH) {
                let read = reads.fetch_add(1, Ordering::SeqCst);
                let generation = generations[read.min(generations.len() - 1)];
                (200, paused_deployment(generation).to_string())
            } else if request_line.starts_with(REPLICA_SETS_PATH) {
                (200, replica_sets.to_string())
            } else if request_line.starts_with(DEPLOYMENT_PUT) {
                match put {
                    (200, _) => (200, paused_deployment(4).to_string()),
                    (code, reason) => api_status(code, reason, "the object has been modified"),
                }
            } else {
                api_status(
                    404,
                    "NotFound",
                    "the server could not find the requested resource",
                )
            }
        })
    }

    fn rows(revision: &str, failing: usize) -> Vec<Value> {
        let prefix = revision.as_bytes()[0];
        (0..10)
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

    fn store(candidate_failures: usize, candidate_spans: bool) -> FakeImbh {
        let mut spans = rows(NEWER, 0);
        if candidate_spans {
            spans.extend(rows(IDLE, candidate_failures));
        }
        FakeImbh::serving(spans)
    }

    fn app() -> FakeImbh {
        FakeImbh::start(|_| (200, "{}".to_owned()))
    }

    fn paired(failures: usize, count: usize, delay: bool, routes: bool) -> (FakeImbh, FakeImbh) {
        let reply = move |i| {
            let revision = if i % 2 == 0 { NEWER } else { IDLE };
            let status = if revision == IDLE && i / 2 < failures {
                500
            } else {
                200
            };
            (revision, status)
        };
        let app = FakeImbh::responding("http", Ok, move |i, _| {
            let (revision, status) = reply(i);
            (
                status,
                format!("x-revgate-revision: {revision}\r\n"),
                String::new(),
            )
        });
        let requests = app.requests.clone();
        let imbh = FakeImbh::start(move |attempt| {
            let rows: Vec<_> = requests
                .lock()
                .unwrap()
                .iter()
                .enumerate()
                .take(if delay && attempt == 0 { 20 } else { count })
                .map(|(i, request)| {
                    let (_, parent) = request
                        .headers
                        .iter()
                        .find(|(k, _)| k == "traceparent")
                        .unwrap();
                    let (revision, status) = reply(i);
                    json!({"trace_id": &parent[3..35], "span_id": format!("{:016x}",i+1),
                        "route": if routes && i >= 20 {"GET /health"} else {ROUTE},
                        "revision": revision, "http_status": status})
                })
                .collect();
            (200, json!(rows).to_string())
        });
        (imbh, app)
    }

    #[test]
    fn waits_for_the_tail_after_both_floors_are_met() {
        let (imbh, app) = paired(0, 22, true, false);
        let api = cluster(&[4], (200, ""));
        let config = kubeconfig("gate-tail", &[("fake", &api.url)], "fake");
        let output = run(&gate(&imbh, &app, &[]), &config, &[]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(imbh.request_count(), 2);
        assert_eq!(puts(&api).len(), 1);
    }

    fn gate(imbh: &FakeImbh, app: &FakeImbh, extra: &[&str]) -> Vec<String> {
        let mut args: Vec<String> = [
            "gate",
            "--imbh-url",
            &imbh.url,
            "--namespace",
            "demo",
            "--deployment",
            "checkout",
            "--route",
            ROUTE,
            "--url",
            &format!("{}/checkout", app.url),
            "--count",
            if extra.contains(&"GET /health") {
                "40"
            } else {
                "22"
            },
            "--run-id",
            "smoke-42",
            "--expected-per-revision",
            "10",
        ]
        .map(String::from)
        .to_vec();
        args.extend(extra.iter().map(|a| (*a).to_owned()));
        for (flag, value) in [("--timeout", "10s"), ("--output", "json")] {
            if !extra.contains(&flag) {
                args.extend([flag.to_owned(), value.to_owned()]);
            }
        }
        args
    }

    fn report(output: &Output) -> Value {
        common::json_stdout(output, &serde_json::from_str(COMPARE_SCHEMA).unwrap())
    }

    fn puts(api: &FakeImbh) -> Vec<Value> {
        api.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.request_line.starts_with(DEPLOYMENT_PUT))
            .map(|r| serde_json::from_str(&r.body).unwrap())
            .collect()
    }

    fn sent(answered: u64) -> Value {
        json!({"requested": answered, "sent": answered, "answered": answered})
    }

    #[test]
    fn strict_and_default_gate_hold_without_answers() {
        let imbh = store(0, true);
        let api = cluster(&[4], (200, ""));
        let config = kubeconfig("gate-missing-probes", &[("fake", &api.url)], "fake");
        for flags in [vec!["--strict", "--max-delta-pp", "100"], vec![]] {
            let mut args = gate(&imbh, &app(), &flags);
            let url = args.iter().position(|arg| arg == "--url").unwrap() + 1;
            args[url] = "http://127.0.0.1:0/checkout".into();
            let output = run(&args, &config, &[]);
            assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
            assert_eq!(report(&output)["policy"]["probes_complete"], false);
        }
        assert!(puts(&api).is_empty());
    }

    #[test]
    fn strict_small_sample_never_writes() {
        for dry in [false, true] {
            let (imbh, app) = paired(0, 22, false, false);
            let api = cluster(&[4], (200, ""));
            let config = kubeconfig("gate-strict", &[("fake", &api.url)], "fake");
            let mut extra = vec!["--strict"];
            if dry {
                extra.push("--dry-run");
            }
            let output = run(&gate(&imbh, &app, &extra), &config, &[]);
            assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
            let found = report(&output);
            assert_eq!(found["gate"]["action"], "none");
            assert_eq!(found["policy"]["confidence"]["reason"], "unresolved");
            assert!(puts(&api).is_empty());
        }
    }

    #[test]
    fn unrelated_spans_never_authorize_a_write() {
        for failures in [0, 5] {
            let api = cluster(&[4], (200, ""));
            let config = kubeconfig("gate-unrelated", &[("fake", &api.url)], "fake");
            let output = run(&gate(&store(failures, true), &app(), &[]), &config, &[]);
            assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
            assert!(puts(&api).is_empty());
        }
    }

    #[test]
    fn a_pass_resumes_the_rollout() {
        let (imbh, app) = paired(0, 22, false, false);
        let api = cluster(&[4], (200, ""));
        let config = kubeconfig("gate-pass", &[("fake", &api.url)], "fake");

        let output = run(&gate(&imbh, &app, &[]), &config, &[]);

        assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
        let found = report(&output);
        assert_eq!(found["status"], "pass");
        assert_eq!(found["baseline"]["revision"], NEWER);
        assert_eq!(found["candidate"]["revision"], IDLE);
        assert_eq!(
            found["gate"],
            json!({"action": "resume", "dry_run": false, "applied": true, "requests": sent(22)})
        );
        let put = puts(&api);
        assert_eq!(put.len(), 1);
        assert_eq!(put[0]["spec"]["paused"], false);
        assert_eq!(put[0]["spec"]["template"], template(None, "checkout:2.0"));
        assert_eq!(put[0]["metadata"]["resourceVersion"], "777");
        assert_eq!(app.request_count(), 22);
        assert!(
            app.requests.lock().unwrap().iter().all(|r| r
                .headers
                .iter()
                .any(|(name, value)| name == "x-revgate-run-id" && value == "smoke-42")),
            "every request carries the run ID"
        );
        assert!(
            stderr(&output).contains(&format!(
                "revgate: resumed the rollout of Deployment checkout at revision 3 ({IDLE})"
            )),
            "{}",
            stderr(&output)
        );
    }

    #[test]
    fn a_regression_undoes_the_rollout_to_the_template_of_the_baseline() {
        let (imbh, app) = paired(5, 22, false, false);
        let api = cluster(&[4], (200, ""));
        let config = kubeconfig("gate-regression", &[("fake", &api.url)], "fake");

        let output = run(&gate(&imbh, &app, &[]), &config, &[]);

        assert_eq!(output.status.code(), Some(1), "stderr: {}", stderr(&output));
        let found = report(&output);
        assert_eq!(found["status"], "regression");
        assert_eq!(
            found["gate"],
            json!({"action": "undo", "dry_run": false, "applied": true, "requests": sent(22)})
        );
        let put = puts(&api);
        assert_eq!(put.len(), 1);
        assert_eq!(put[0]["spec"]["paused"], false);
        assert_eq!(put[0]["spec"]["template"], template(None, "checkout:1.0"));
        assert!(
            stderr(&output).contains(&format!(
                "revgate: undid the rollout of Deployment checkout to revision 2 ({NEWER})"
            )),
            "{}",
            stderr(&output)
        );
    }

    #[test]
    fn an_inconclusive_result_leaves_the_rollout_as_it_is() {
        let (imbh, app) = paired(0, 20, false, false);
        let api = cluster(&[4], (200, ""));
        let config = kubeconfig("gate-inconclusive", &[("fake", &api.url)], "fake");

        let output = run(&gate(&imbh, &app, &["--timeout", "2s"]), &config, &[]);

        assert_eq!(output.status.code(), Some(3), "stderr: {}", stderr(&output));
        let found = report(&output);
        assert_eq!(found["status"], "inconclusive");
        assert_eq!(
            found["gate"],
            json!({"action": "none", "dry_run": false, "applied": false, "requests": sent(22)})
        );
        assert!(puts(&api).is_empty());
        assert!(
            stderr(&output).contains("revgate: left the rollout of Deployment checkout as it is"),
            "{}",
            stderr(&output)
        );
    }

    #[test]
    fn a_dry_run_names_the_action_and_changes_nothing() {
        let (imbh, app) = paired(5, 22, false, false);
        let api = cluster(&[4], (200, ""));
        let config = kubeconfig("gate-dry-run", &[("fake", &api.url)], "fake");

        let output = run(&gate(&imbh, &app, &["--dry-run"]), &config, &[]);

        assert_eq!(output.status.code(), Some(1), "stderr: {}", stderr(&output));
        assert_eq!(
            report(&output)["gate"],
            json!({"action": "undo", "dry_run": true, "applied": false, "requests": sent(22)})
        );
        assert!(puts(&api).is_empty());
        assert_eq!(api.request_count(), 2);
        assert!(
            stderr(&output).contains(&format!(
                "revgate: dry run: would undo the rollout of Deployment checkout to revision 2 ({NEWER})"
            )),
            "{}",
            stderr(&output)
        );
    }

    #[test]
    fn a_deployment_changed_while_it_was_judged_is_left_alone() {
        let (imbh, app) = paired(0, 22, false, false);
        let api = cluster(&[4, 5], (200, ""));
        let config = kubeconfig("gate-changed", &[("fake", &api.url)], "fake");

        let output = run(&gate(&imbh, &app, &[]), &config, &[]);

        assert_eq!(output.status.code(), Some(7), "stderr: {}", stderr(&output));
        let found = report(&output);
        assert_eq!(found["status"], "cluster_failed");
        let error = found["error"].as_str().unwrap();
        assert_eq!(
            error,
            "the verdict is pass, but revgate could not confirm resume for the rollout: Deployment checkout changed while revgate judged it, from generation 4 to 5"
        );
        assert!(stderr(&output).contains(error), "{}", stderr(&output));
        assert!(puts(&api).is_empty());
    }

    #[test]
    fn reread_must_identify_the_same_paused_rollout_before_either_write() {
        for (case, failures) in [
            ("recreated", 0),
            ("resumed", 5),
            ("baseline", 5),
            ("candidate", 0),
            ("template", 5),
            ("version", 0),
            ("revision", 0),
            ("missing", 5),
            ("empty", 0),
            ("deleting", 0),
            ("no-generation", 0),
            ("ambiguous", 5),
        ] {
            let (imbh, app) = paired(failures, 22, false, false);
            let reads = AtomicUsize::new(0);
            let api = FakeImbh::routing(move |line| {
                if line.starts_with(DEPLOYMENT_PATH) {
                    let mut dep = paused_deployment(4);
                    if reads.fetch_add(1, Ordering::SeqCst) > 0 {
                        match case {
                            "recreated" => dep["metadata"]["uid"] = json!("new-uid"),
                            "resumed" => dep["spec"]["paused"] = json!(false),
                            "version" => dep["metadata"]["resourceVersion"] = json!(""),
                            "no-generation" => dep["metadata"]["generation"] = Value::Null,
                            "deleting" => {
                                dep["metadata"]["deletionTimestamp"] = json!("2026-01-01T00:00:00Z")
                            }
                            _ => {}
                        }
                    }
                    return (200, dep.to_string());
                }
                if line.starts_with(REPLICA_SETS_PATH) {
                    let mut sets = rollout();
                    if reads.load(Ordering::SeqCst) > 1 {
                        let items = sets["items"].as_array_mut().unwrap();
                        match case {
                            "recreated" => {
                                for rs in items {
                                    rs["metadata"]["ownerReferences"][0]["uid"] = json!("new-uid");
                                }
                            }
                            "baseline" => items[1]["metadata"]["uid"] = json!("new-baseline"),
                            "candidate" => items[0]["metadata"]["uid"] = json!("new-candidate"),
                            "template" => {
                                items[1]["spec"]["template"] = template(Some(NEWER), "unjudged")
                            }
                            "empty" => items[0]["metadata"]["uid"] = json!(""),
                            "missing" => items[0]["metadata"]["uid"] = Value::Null,
                            "revision" => {
                                items[1]["metadata"]["labels"]["pod-template-hash"] =
                                    json!("another")
                            }
                            "ambiguous" => {
                                items[2]["metadata"]["annotations"]["deployment.kubernetes.io/revision"] =
                                    json!("3")
                            }
                            _ => {}
                        }
                    }
                    return (200, sets.to_string());
                }
                (200, paused_deployment(4).to_string())
            });
            let cfg = kubeconfig("gate-recheck", &[("fake", &api.url)], "fake");
            let output = run(&gate(&imbh, &app, &[]), &cfg, &[]);
            assert_eq!(output.status.code(), Some(7), "{case} {}", stderr(&output));
            assert!(puts(&api).is_empty(), "{case}");
        }
    }

    #[test]
    fn unpaused_or_unidentified_deployments_never_receive_probes() {
        for field in ["paused", "generation", "uid"] {
            let mut dep = paused_deployment(4);
            if field == "paused" {
                dep["spec"][field] = json!(false)
            } else {
                dep["metadata"][field] = Value::Null
            }
            let api = api(Some(dep), rollout());
            let cfg = kubeconfig("gate-preflight", &[("fake", &api.url)], "fake");
            let (imbh, app) = paired(0, 22, false, false);
            assert_eq!(
                run(&gate(&imbh, &app, &[]), &cfg, &[]).status.code(),
                Some(7)
            );
            assert_eq!(app.request_count(), 0);
            assert!(puts(&api).is_empty());
        }
    }

    #[test]
    fn unrelated_replica_sets_and_status_updates_do_not_block_the_current_version() {
        let reads = AtomicUsize::new(0);
        let api = FakeImbh::routing(move |line| {
            if line.starts_with(REPLICA_SETS_PATH) {
                let mut listed = rollout();
                listed["items"].as_array_mut().unwrap().push(replica_set(
                    IDLE,
                    "3",
                    1,
                    Some(1),
                    "other",
                ));
                return (200, listed.to_string());
            }
            let mut dep = paused_deployment(4);
            dep["metadata"]["resourceVersion"] =
                json!(reads.fetch_add(1, Ordering::SeqCst).to_string());
            (200, dep.to_string())
        });
        let cfg = kubeconfig("gate-current-version", &[("fake", &api.url)], "fake");
        let (imbh, app) = paired(0, 22, false, false);
        let output = run(&gate(&imbh, &app, &[]), &cfg, &[]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(puts(&api)[0]["metadata"]["resourceVersion"], "1");
    }

    #[test]
    fn a_lost_put_response_never_replays_the_update() {
        let api = cluster(&[4], (0, "lost"));
        let cfg = kubeconfig("gate-lost", &[("fake", &api.url)], "fake");
        let (imbh, app) = paired(0, 22, false, false);
        let output = run(&gate(&imbh, &app, &[]), &cfg, &[]);
        assert_eq!(output.status.code(), Some(7));
        assert_eq!(puts(&api).len(), 1);
        assert!(stderr(&output).contains("verify the Deployment before retrying"));
    }

    #[test]
    fn a_refused_update_is_cluster_failed() {
        let (imbh, app) = paired(5, 22, false, false);
        let api = cluster(&[4], (409, "Conflict"));
        let config = kubeconfig("gate-conflict", &[("fake", &api.url)], "fake");

        let output = run(&gate(&imbh, &app, &[]), &config, &[]);

        assert_eq!(output.status.code(), Some(7), "stderr: {}", stderr(&output));
        let error = report(&output)["error"].as_str().unwrap().to_owned();
        assert!(
            error.starts_with("the verdict is regression, but revgate could not confirm undo for the rollout: cannot update Deployment checkout in namespace demo: the API server answered 409 Conflict"),
            "{error}"
        );
        assert_eq!(puts(&api).len(), 1);
    }

    #[test]
    fn a_finished_rollout_fails_before_any_request_is_sent() {
        let (imbh, app) = paired(0, 22, false, false);
        let mut finished = paused_deployment(4);
        finished["metadata"]["annotations"]["deployment.kubernetes.io/revision"] = json!("2");
        let api = api(
            Some(finished),
            replica_set_list(vec![
                replica_set(NEWER, "2", 2, Some(2), UID),
                replica_set(OLDER, "1", 0, None, UID),
            ]),
        );
        let config = kubeconfig("gate-finished", &[("fake", &api.url)], "fake");

        let output = run(&gate(&imbh, &app, &[]), &config, &[]);

        assert_eq!(output.status.code(), Some(7), "stderr: {}", stderr(&output));
        assert_eq!(report(&output)["status"], "cluster_failed");
        assert_eq!(app.request_count(), 0);
        assert_eq!(imbh.request_count(), 0);
    }

    #[test]
    fn an_api_server_that_never_answers_ends_gate_within_the_timeout() {
        let (imbh, app) = paired(0, 22, false, false);
        let url = silent_server();
        let config = kubeconfig("gate-silent", &[("fake", &url)], "fake");

        common::warm_up();
        let started = Instant::now();
        let output = run(&gate(&imbh, &app, &["--timeout", "2s"]), &config, &[]);
        let elapsed = started.elapsed();

        assert_eq!(output.status.code(), Some(7), "stderr: {}", stderr(&output));
        let found = report(&output);
        assert_eq!(found["status"], "cluster_failed");
        let error = found["error"].as_str().unwrap();
        assert!(
            error.contains("did not answer within the timeout"),
            "{error}"
        );
        assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
        assert_eq!(app.request_count(), 0);
        assert_eq!(imbh.request_count(), 0);
    }

    #[test]
    fn a_gate_of_several_routes_reports_the_action_once() {
        let (imbh, app) = paired(0, 40, false, true);
        let api = cluster(&[4], (200, ""));
        let config = kubeconfig("gate-routes", &[("fake", &api.url)], "fake");

        let output = run(
            &gate(&imbh, &app, &["--route", "GET /health"]),
            &config,
            &[],
        );

        assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
        let found = report(&output);
        assert_eq!(found["routes"].as_array().unwrap().len(), 2);
        assert_eq!(
            found["gate"],
            json!({"action": "resume", "dry_run": false, "applied": true, "requests": sent(40)})
        );
        assert_eq!(puts(&api).len(), 1);
    }

    #[test]
    fn the_text_report_names_the_action() {
        let (imbh, app) = paired(0, 22, false, false);
        let api = cluster(&[4], (200, ""));
        let config = kubeconfig("gate-text", &[("fake", &api.url)], "fake");

        let output = run(
            &gate(&imbh, &app, &["--output", "text", "--dry-run"]),
            &config,
            &[],
        );

        assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
        let text = String::from_utf8(output.stdout).unwrap();
        let line = text
            .lines()
            .find(|line| line.trim_start().starts_with("gate "))
            .unwrap_or_else(|| panic!("{text}"));
        assert_eq!(
            line.trim_start().strip_prefix("gate").map(str::trim_start),
            Some("would resume the rollout (dry run); sent 22 of 22 requests, 22 answered"),
            "{text}"
        );
    }
}
