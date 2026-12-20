#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod common;
use common::{FakeImbh, run_with_env};
use revgate::report::COMPARE_SCHEMA;
use serde_json::{Value, json};

const END: u64 = 1767225600;
fn series(rev: &str, pod: &str, status: &str, n: u64) -> Value {
    let values: Vec<_> = (0..=15)
        .map(|i| json!([END - 900 + 60 * i, (100 + n * i / 15).to_string()]))
        .collect();
    json!({"metric":{"__name__":"http_requests_total","namespace":"demo","deployment":"checkout","revision":rev,"pod_uid":pod,"method":"GET","route":"/checkout","status":status},"values":values})
}
fn fixture(n: u64, f: u64) -> Vec<Value> {
    let mut rows = vec![];
    for (rev, pod, total, errors) in [
        ("blue", "a", 9000, 5),
        ("blue", "b", 1000, 0),
        ("green", "c", 9000, f),
        ("green", "d", n - 9000, 0),
    ] {
        rows.push(series(rev, pod, "5xx", errors));
        rows.push(series(rev, pod, "other", total - errors));
    }
    rows
}
fn matrix(rows: Vec<Value>) -> Value {
    json!({"status":"success","data":{"resultType":"matrix","result":rows}})
}
fn execute(server: &FakeImbh, extra: &[&str], code: i32) -> Value {
    let mut args = [
        "compare",
        "--namespace",
        "demo",
        "--deployment",
        "checkout",
        "--route",
        "GET /checkout",
        "--baseline",
        "blue",
        "--candidate",
        "green",
        "--expected-per-revision",
        "10000",
        "--max-delta-pp",
        "0.02",
        "--live",
        "15m",
        "--until",
        "2026-01-01T00:00:00Z",
        "--prometheus-url",
        &server.url,
        "--baseline-pods",
        "a,b",
        "--candidate-pods",
        "c,d",
    ]
    .map(String::from)
    .to_vec();
    args.extend(extra.iter().map(|s| s.to_string()));
    let out = run_with_env(&args, &[("REVGATE_PROMETHEUS_TOKEN", "redaction-sentinel")]);
    for stream in [&out.stdout, &out.stderr] {
        assert!(!String::from_utf8_lossy(stream).contains("redaction-sentinel"));
    }
    assert_eq!(
        out.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    common::json_stdout(&out, &serde_json::from_str(COMPARE_SCHEMA).unwrap())
}
fn check(data: Value, extra: &[&str], code: i32) -> Value {
    let server = FakeImbh::start(move |_| (200, data.to_string()));
    execute(&server, extra, code)
}
#[test]
fn fixed_counter_window() {
    for (n, f, code) in [(10000, 6, 0), (10000, 9, 1), (9999, 6, 3)] {
        let data = matrix(fixture(n, f));
        let server = FakeImbh::start(move |_| (200, data.to_string()));
        let report = execute(&server, &[], code);
        assert_eq!(report, execute(&server, &[], code));
        assert_eq!(report["candidate"]["observed"], n);
        assert_eq!(report["coverage"]["source"], "prometheus");
        assert_eq!(report["coverage"]["traces"], "not_requested");
        if n == 10000 {
            assert_eq!(report["delta_pp"], if f == 6 { 0.01 } else { 0.04 });
        }
        for (path, fields) in server.get_requests() {
            assert_eq!(path, "/api/v1/query");
            assert!(fields.contains(&("time".to_string(), END.to_string())));
        }
    }
}
#[test]
fn incomplete_coverage_cannot_pass() {
    for index in 0..5 {
        let mut rows = fixture(10000, 6);
        match index {
            0 => {
                rows.pop();
            }
            1 => {
                rows[1]["values"].as_array_mut().unwrap().remove(5);
            }
            2 => rows[0]["metric"]["namespace"] = json!("wrong"),
            3 => rows[1]["values"][7][1] = json!("0"),
            _ => {
                rows[2]["values"].as_array_mut().unwrap().pop();
            }
        }
        let report = check(matrix(rows), &[], 3);
        assert_ne!(report["coverage"]["reason"], "complete");
    }
}
#[test]
fn failures_are_redacted() {
    let mut partial = matrix(fixture(10000, 6));
    partial["warnings"] = json!(["secret"]);
    let mut invalid = fixture(10000, 6);
    invalid[0]["values"][0][1] = json!("NaN");
    for (status, body) in [
        (401, "secret".into()),
        (200, "secret".into()),
        (200, partial.to_string()),
        (200, matrix(invalid).to_string()),
    ] {
        let server = FakeImbh::start(move |_| (status, body.clone()));
        assert!(!execute(&server, &[], 4).to_string().contains("secret"));
    }
}

#[test]
fn shared_policy_and_deadline() {
    let rows = fixture(10000, 6);
    check(matrix(rows.clone()), &["--strict"], 3);
    check(matrix(rows), &["--max-5xx-pct", "0.05"], 1);
    let slow = FakeImbh::start(|_| {
        std::thread::sleep(std::time::Duration::from_millis(300));
        (200, matrix(fixture(10000, 6)).to_string())
    });
    execute(&slow, &["--timeout", "50ms"], 4);
}
