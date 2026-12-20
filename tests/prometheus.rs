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
    execute_source(server, extra, code, false)
}
fn execute_source(server: &FakeImbh, extra: &[&str], code: i32, ch: bool) -> Value {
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
        if extra.contains(&"--deadline-ms") {
            "1000"
        } else {
            "10000"
        },
        "--max-delta-pp",
        "0.02",
        "--live",
        "15m",
        "--until",
        "2026-01-01T00:00:00Z",
        if ch {
            "--clickhouse-url"
        } else {
            "--prometheus-url"
        },
        &server.url,
        "--baseline-pods",
        "a,b",
        "--candidate-pods",
        "c,d",
    ]
    .map(String::from)
    .to_vec();
    if ch {
        args.extend(
            [
                "--store",
                "clickhouse",
                "--clickhouse-metrics-table",
                "snapshots",
            ]
            .map(String::from),
        );
    }
    args.extend(extra.iter().map(|s| s.to_string()));
    let out = run_with_env(
        &args,
        &[
            ("REVGATE_PROMETHEUS_TOKEN", "redaction-sentinel"),
            ("REVGATE_CLICKHOUSE_PASSWORD", "redaction-sentinel"),
        ],
    );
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

fn histogram(within: u64) -> Vec<Value> {
    let mut rows = vec![];
    for (rev, pod, total, fast) in [
        ("blue", "a", 900, 900),
        ("blue", "b", 100, 100),
        ("green", "c", 900, 900),
        ("green", "d", 100, within),
    ] {
        for status in ["other", "5xx"] {
            let (n, k) = if status == "other" {
                (total, fast)
            } else {
                (0, 0)
            };
            rows.push(series(rev, pod, status, n));
            for (le, count) in [("2.0", k), ("+Inf", n), ("", n)] {
                let mut row = series(rev, pod, status, count);
                if le == "2.0" {
                    for (i, point) in row["values"].as_array_mut().unwrap().iter_mut().enumerate() {
                        point[1] = json!((100 + (n * i as u64 / 15).min(k)).to_string());
                    }
                }
                row["metric"]["__name__"] = if le.is_empty() {
                    json!("http_request_duration_seconds_count")
                } else {
                    row["metric"]["le"] = json!(le);
                    json!("http_request_duration_seconds_bucket")
                };
                rows.push(row);
            }
        }
    }
    rows
}
fn latency(rows: Vec<Value>, pct: &str, extra: &[&str], code: i32) -> Value {
    let mut flags = vec!["--deadline-ms", "2000", "--min-within-pct", pct];
    flags.extend_from_slice(extra);
    check(matrix(rows), &flags, code)
}
#[test]
fn weighted_deadline() {
    for (fast, pct, code) in [
        (90, "99", 0),
        (89, "99", 1),
        (0, "0", 0),
        (100, "100", 0),
        (99, "100", 1),
    ] {
        let report = latency(histogram(fast), pct, &[], code);
        assert_eq!(report["candidate"]["http_5xx"], 0);
        assert_eq!(report["deadline"]["candidate"]["within"], 900 + fast);
        assert_eq!(report["deadline"]["candidate"]["total"], 1000);
    }
}
#[test]
fn invalid_histograms_block_promotion() {
    for i in 0..7 {
        let mut rows = histogram(90);
        match i {
            0 => {
                rows.remove(1);
            }
            1 => {
                rows[1]["metric"]["le"] = json!("5");
            }
            2 => {
                rows[1]["values"][5][1] = json!("0");
            }
            3 => {
                rows[1]["values"].as_array_mut().unwrap().pop();
            }
            4 => {
                rows.push(rows[1].clone());
            }
            5 => {
                rows[3]["values"][15][1] = json!("1001");
            }
            _ => {
                rows[1]["metric"]["__name__"] = json!("http_request_duration_milliseconds_bucket");
            }
        }
        latency(rows, "99", &[], if i < 4 { 3 } else { 4 });
    }
}

#[test]
fn missing_route_does_not_mask_a_known_latency_regression() {
    let report = latency(histogram(89), "99", &["--route", "GET /empty"], 1);
    assert_eq!(report["routes"][0]["deadline"]["status"], "regression");
    assert_eq!(report["routes"][1]["deadline"]["status"], "inconclusive");
    assert_eq!(report["routes"][1]["coverage"]["reason"], "missing_series");
    let mut rows = histogram(90);
    rows[1]["values"][15][1] = json!("1001");
    latency(rows, "99", &[], 4);
}

#[test]
fn unsupported_combinations_do_not_query() {
    let server = FakeImbh::serving(vec![]);
    for extra in [
        vec![
            "--strict",
            "--deadline-ms",
            "2000",
            "--min-within-pct",
            "99",
        ],
        vec!["--deadline-ms", "2000"],
        vec!["--min-within-pct", "99"],
        vec![
            "--deadline-ms",
            "18446744073709551615",
            "--min-within-pct",
            "99",
        ],
        vec!["--max-p95-increase-pct", "5"],
    ] {
        let mut args = vec![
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
            "1",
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
        ];
        args.extend(extra);
        assert_eq!(
            run_with_env(&args.into_iter().map(String::from).collect::<Vec<_>>(), &[])
                .status
                .code(),
            Some(2)
        );
    }
    assert_eq!(server.request_count(), 0);
}

fn clickhouse_rows(rows: Vec<Value>) -> Value {
    let data: Vec<_> = rows
        .into_iter()
        .map(|row| {
            let mut record = row["metric"].clone();
            record["points"] = row["values"].clone();
            record
        })
        .collect();
    json!({"rows":data.len(),"data":data})
}

fn parity(rows: Vec<Value>, flags: &[&str], code: i32) {
    let mut expected = check(matrix(rows.clone()), flags, code);
    let data = clickhouse_rows(rows);
    let server = FakeImbh::start(move |_| (200, data.to_string()));
    let actual = execute_source(&server, flags, code, true);
    assert_eq!(actual, execute_source(&server, flags, code, true));
    for query in server.clickhouse_queries() {
        assert!(query.sql.starts_with("SELECT "));
        for metric in [
            "http_request_duration_seconds_bucket",
            "http_request_duration_seconds_count",
        ] {
            assert_eq!(query.sql.contains(metric), flags.contains(&"--deadline-ms"));
        }
        assert!(!query.sql.contains("checkout"));
        assert_eq!(query.param("table"), Some("snapshots"));
        assert_eq!(query.param("start"), Some("1767224700"));
        assert_eq!(query.param("end"), Some("1767225600"));
        assert_eq!(query.header("x-clickhouse-key"), Some("redaction-sentinel"));
    }
    if code != 4 {
        expected["rate_from"] = json!("clickhouse");
        if let Some(routes) = expected.get_mut("routes").and_then(Value::as_array_mut) {
            for route in routes {
                route["coverage"]["source"] = json!("clickhouse");
            }
        } else {
            expected["coverage"]["source"] = json!("clickhouse");
        }
        assert_eq!(actual, expected);
    }
}

#[test]
fn clickhouse_counter_parity() {
    for (n, f, code) in [(10000, 6, 0), (10000, 9, 1), (9999, 6, 3)] {
        parity(fixture(n, f), &[], code);
    }
    parity(fixture(10000, 6), &["--strict"], 3);
    parity(fixture(10000, 6), &["--max-5xx-pct", "0.05"], 1);
    for i in 0..4 {
        let mut rows = fixture(10000, 6);
        match i {
            0 => rows.truncate(4),
            1 => {
                rows[1]["values"].as_array_mut().unwrap().remove(6);
            }
            2 => rows[1]["values"][7][1] = json!("0"),
            _ => {
                rows.pop();
            }
        }
        parity(rows, &[], 3);
    }
}
#[test]
fn clickhouse_partial_answers_fail_closed() {
    let mut data = clickhouse_rows(fixture(10000, 6));
    data["rows"] = json!(9);
    for (status, body) in [
        (200, data.to_string()),
        (200, "secret".into()),
        (401, "secret".into()),
        (302, "secret".into()),
    ] {
        let server = FakeImbh::start(move |_| (status, body.clone()));
        assert!(
            !execute_source(&server, &[], 4, true)
                .to_string()
                .contains("secret")
        );
    }
}

#[test]
fn clickhouse_deadline_parity() {
    let flags = ["--deadline-ms", "2000", "--min-within-pct", "99"];
    parity(histogram(90), &flags, 0);
    parity(histogram(89), &flags, 1);
    parity(
        histogram(89),
        &[
            "--deadline-ms",
            "2000",
            "--min-within-pct",
            "99",
            "--route",
            "GET /empty",
        ],
        1,
    );
    for i in 0..6 {
        let mut rows = histogram(90);
        match i {
            0..=2 => {
                rows.remove(i + 1);
            }
            3 => rows[1]["values"][7][1] = json!("0"),
            4 => rows.push(rows[1].clone()),
            _ => rows[2]["values"][15][1] = json!("1001"),
        }
        parity(rows, &flags, if i < 4 { 3 } else { 4 });
    }
}

#[test]
fn clickhouse_requires_complete_explicit_live_options() {
    let server = FakeImbh::serving(vec![]);
    for (skip, extra) in [
        ("--until", vec![]),
        ("--baseline-pods", vec![]),
        ("--candidate-pods", vec![]),
        ("--store", vec![]),
        ("--clickhouse-metrics-table", vec![]),
        ("", vec!["--strict"]),
        ("", vec!["--rate-from", "metrics"]),
        ("", vec!["--clickhouse-table", "otel_traces"]),
    ] {
        let mut args = vec!["compare".to_owned()];
        for (flag, value) in [
            ("--namespace", "demo"),
            ("--deployment", "checkout"),
            ("--route", "GET /checkout"),
            ("--baseline", "blue"),
            ("--candidate", "green"),
            ("--expected-per-revision", "1000"),
            ("--live", "15m"),
            ("--until", "2026-01-01T00:00:00Z"),
            ("--store", "clickhouse"),
            ("--clickhouse-url", server.url.as_str()),
            ("--clickhouse-metrics-table", "snapshots"),
            ("--baseline-pods", "a,b"),
            ("--candidate-pods", "c,d"),
            ("--deadline-ms", "2000"),
            ("--min-within-pct", "99"),
        ] {
            if flag != skip {
                args.extend([flag, value].map(String::from));
            }
        }
        args.extend(extra.into_iter().map(String::from));
        assert_eq!(run_with_env(&args, &[]).status.code(), Some(2), "{args:?}");
    }
    assert_eq!(server.request_count(), 0);
}
