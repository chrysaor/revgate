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
fn source_args(server: &FakeImbh, extra: &[&str], ch: bool) -> Vec<String> {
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
    args
}
fn execute_source(server: &FakeImbh, extra: &[&str], code: i32, ch: bool) -> Value {
    let args = source_args(server, extra, ch);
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
            assert_eq!(
                query.sql.contains(metric),
                flags.contains(&"--deadline-ms")
                    || flags.iter().any(|arg| arg.ends_with("-increase-pct"))
            );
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

#[test]
fn mutation_trusted_origins_with_and_without_tls() {
    use revgate::aligned::Endpoint;
    assert_eq!(
        "https://metrics.example".parse::<Endpoint>().is_ok(),
        cfg!(feature = "tls")
    );
    for invalid in [
        "http://metrics.example",
        "http://127.0.0.1/path",
        "http://user@127.0.0.1",
        "http://127.0.0.1/?x=1",
        "http://127.0.0.1/#a",
    ] {
        assert!(invalid.parse::<Endpoint>().is_err(), "{invalid}");
    }
    for valid in ["http://127.0.0.1:9090", "http://[::1]:9090/"] {
        assert!(valid.parse::<Endpoint>().is_ok(), "{valid}");
    }
}

#[test]
fn mutation_distinct_pods() {
    use revgate::aligned::Pods;
    let pods = (0..256)
        .map(|n| format!("uid-{n}"))
        .collect::<Vec<_>>()
        .join(",");
    assert!(pods.parse::<Pods>().is_ok());
    assert!("x".repeat(128).parse::<Pods>().is_ok());
    for invalid in [
        "x".repeat(129),
        format!("{pods},more"),
        "a,a".into(),
        "a,".into(),
        "bad!".into(),
    ] {
        assert!(invalid.parse::<Pods>().is_err());
    }
    let server = FakeImbh::serving(vec![]);
    let mut args = source_args(&server, &[], false);
    let idx = args.iter().position(|v| v == "c,d").unwrap();
    args[idx] = "b,c".into();
    let out = run_with_env(&args, &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("disjoint"));
    assert_eq!(server.request_count(), 0);
}

#[test]
fn mutation_exact_selector_and_token_validation() {
    let data = matrix(fixture(10000, 6)).to_string();
    let server = FakeImbh::start(move |_| (200, data.clone()));
    for bad in ["", "a b", "bad\ntoken"] {
        let out = run_with_env(
            &source_args(&server, &[], false),
            &[("REVGATE_PROMETHEUS_TOKEN", bad)],
        );
        assert_eq!(out.status.code(), Some(4));
    }
    assert_eq!(server.request_count(), 0);
    execute(&server, &[], 0);
    let requests = server.get_requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].1.contains(&(
        "query".into(),
        r#"{__name__="http_requests_total",namespace="demo",deployment="checkout",revision=~"blue|green",method=~"GET",route=~"/checkout"}[901s]"#.into()
    )));
}

#[test]
fn mutation_bad_labels_and_imprecise_samples_fail_closed() {
    for (key, value) in [
        ("job", ""),
        ("instance", ""),
        ("method", "GET POST"),
        ("method", ""),
        ("route", "bad"),
        ("status", "unknown"),
    ] {
        let mut rows = fixture(10000, 6);
        rows[0]["metric"][key] = json!(value);
        parity(rows, &[], 4);
    }
    let mut rows = fixture(10000, 6);
    rows[0]["values"][15][1] = json!("9007199254740992");
    parity(rows, &[], 4);
    for idx in [1, 3] {
        let mut rows = fixture(10000, 6);
        rows.push(histogram(90).remove(idx));
        parity(rows, &[], 4);
    }
    for key in ["warnings", "infos"] {
        let mut data = matrix(fixture(10000, 6));
        data[key] = json!(["partial"]);
        check(data, &[], 4);
    }
    for field in ["status", "resultType"] {
        let mut data = matrix(fixture(10000, 6));
        if field == "status" {
            data[field] = json!("error");
        } else {
            data["data"][field] = json!("vector");
        }
        check(data, &[], 4);
    }
}

#[test]
fn mutation_bucket_precision_is_exact_to_a_millisecond() {
    for (le, code) in [
        ("2.001", 3),
        ("2.0001", 4),
        ("2.", 4),
        (".1", 4),
        ("2.x", 4),
        ("2.0000", 0),
    ] {
        let mut rows = histogram(90);
        rows[1]["metric"]["le"] = json!(le);
        parity(
            rows,
            &["--deadline-ms", "2000", "--min-within-pct", "99"],
            code,
        );
    }
}

#[test]
fn mutation_rejects_clickhouse_exceptions_even_with_complete_rows() {
    let mut data = clickhouse_rows(fixture(10000, 6));
    let header = FakeImbh::with_header("X-ClickHouse-Exception-Code: 159\r\n", data.to_string());
    execute_source(&header, &[], 4, true);
    let body = data.to_string();
    let non_ok = FakeImbh::start(move |_| (206, body.clone()));
    execute_source(&non_ok, &[], 4, true);
    data["exception"] = json!("redaction-sentinel");
    let body = FakeImbh::start(move |_| (200, data.to_string()));
    execute_source(&body, &[], 4, true);
}

#[test]
fn mutation_series_and_response_size_limits() {
    for ch in [false, true] {
        let mut rows = fixture(10000, 6);
        let mut unused = rows[0].clone();
        unused["metric"]["namespace"] = json!("unrelated");
        unused["values"] = json!([]);
        rows.resize(4096, unused.clone());
        for code in [0, 4] {
            let data = if ch {
                clickhouse_rows(rows.clone())
            } else {
                matrix(rows.clone())
            };
            let body = data.to_string();
            let server = FakeImbh::start(move |_| (200, body.clone()));
            execute_source(&server, &[], code, ch);
            rows.push(unused.clone());
        }
        let data = if ch {
            clickhouse_rows(fixture(10000, 6))
        } else {
            matrix(fixture(10000, 6))
        };
        let body = data.to_string();
        let server = FakeImbh::start(move |i| {
            let mut padded = body.clone();
            padded.extend(std::iter::repeat_n(' ', 16_777_216 + i - padded.len()));
            (200, padded)
        });
        execute_source(&server, &[], 0, ch);
        execute_source(&server, &[], 4, ch);
    }
}

#[test]
fn mutation_empty_denominator_is_not_a_zero_error_rate() {
    for (baseline, candidate) in [(10000, 10000), (0, 10000), (10000, 0), (0, 0)] {
        let mut rows = fixture(10000, 6);
        for row in &mut rows {
            let total = if row["metric"]["revision"] == "green" {
                candidate
            } else {
                baseline
            };
            if total == 0 {
                for point in row["values"].as_array_mut().unwrap() {
                    point[1] = json!("100");
                }
            }
        }
        let empty = baseline == 0 || candidate == 0;
        let code = if empty { 3 } else { 0 };
        parity(rows.clone(), &[], code);
        let result = check(matrix(rows), &[], code);
        assert_eq!(result["baseline"]["observed"], baseline);
        assert_eq!(result["candidate"]["observed"], candidate);
        assert_eq!(
            result["coverage"]["reason"],
            if empty {
                "empty_denominator"
            } else {
                "complete"
            }
        );
        assert_eq!(result.get("delta_pp").is_none(), empty);
    }
}

#[test]
fn incomplete_metric_windows_do_not_suggest_trace_diagnostics() {
    for multiple in [false, true] {
        let data = matrix(fixture(9999, 6));
        let server = FakeImbh::start(move |_| (200, data.to_string()));
        let mut flags = vec!["--output", "text"];
        if multiple {
            flags.extend(["--route", "POST /cart"]);
        }
        let out = run_with_env(&source_args(&server, &flags, false), &[]);
        assert_eq!(
            out.status.code(),
            Some(3),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = common::text_stdout(&out);
        assert!(text.contains("Prometheus"), "{text}");
        assert!(!text.contains("revgate doctor"), "{text}");
    }
}

#[test]
fn reject_each_misaligned_window_component_before_querying() {
    let server = FakeImbh::serving(vec![]);
    for clickhouse in [false, true] {
        for (flag, value) in [("--until", "2026-01-01T00:00:01Z"), ("--live", "901s")] {
            let mut args = source_args(&server, &[], clickhouse);
            let index = args.iter().position(|arg| arg == flag).unwrap();
            args[index + 1] = value.into();
            let output = run_with_env(&args, &[]);
            let error = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(2), "{error}");
            assert!(error.contains("whole-minute"), "{error}");
        }
    }
    assert_eq!(server.request_count(), 0);
}

#[test]
fn paired_tail_objectives_on_both_stores() {
    let guide = include_str!("../docs/usage.md");
    for (fast, timely, p95, p99) in [(50, 90, 0, 0), (50, 89, 0, 1), (49, 90, 1, 0)] {
        let rows = paired(fast, timely);
        for (ms, pct, code) in [("250", "95", p95), ("2000", "99", p99)] {
            assert!(guide.contains(&format!("--deadline-ms {ms} --min-within-pct {pct}")));
            parity(
                rows.clone(),
                &["--deadline-ms", ms, "--min-within-pct", pct],
                code,
            );
        }
    }
}

#[path = "../examples/rollout_report.rs"]
#[allow(dead_code)]
mod rollout_report;

fn evaluate_plan(rows: Vec<Value>, ch: bool, plan: &str, floor: u64) -> (u8, String) {
    use clap::Parser;
    use revgate::cli::{Cli, Command};
    let data = if ch {
        clickhouse_rows(rows)
    } else {
        matrix(rows)
    };
    let server = FakeImbh::start(move |_| (200, data.to_string()));
    let mut argv = vec!["revgate".to_owned()];
    argv.extend(source_args(&server, &[], ch));
    let Command::Compare(mut args) = Cli::try_parse_from(argv).unwrap().command else {
        unreachable!()
    };
    args.expected_per_revision = floor.try_into().unwrap();
    let snapshot = rollout_report::collect(&args, plan).unwrap();
    let html = snapshot.html();
    let json = serde_json::to_value(&snapshot).unwrap();
    let out = (snapshot.code, snapshot.markdown());
    let golden = match snapshot.code {
        0 => "<h1>Pass</h1><p>All required checks passed. Review advisory results separately.</p>",
        1 => "<h1>Regression</h1><p>Block promotion. A required check regressed.</p><ul>",
        3 => "<h1>Inconclusive</h1><p>Hold promotion. Required evidence is incomplete.</p><ul>",
        _ => unreachable!(),
    };
    assert!(html.contains(golden));
    assert_eq!(html.matches("<tr><td").count(), snapshot.rows.len());
    assert!(html.starts_with("<!doctype html>"));
    assert!(html.contains(&format!("<h1>{}</h1>", json["status"].as_str().unwrap())));
    assert!(html.contains(if ch { "ClickHouse" } else { "Prometheus" }));
    assert!(html.contains("default-src 'none'"));
    assert!(!html.contains("redaction-sentinel"));
    for row in json["rows"].as_array().unwrap() {
        for field in ["candidate", "baseline", "reason", "outcome", "mode"] {
            assert!(html.contains(row[field].as_str().unwrap()), "{field}");
        }
    }
    for tag in [
        "<script",
        "<link",
        "<iframe",
        "<img",
        "http://127.",
        "https://",
        "url(",
    ] {
        assert!(!html.contains(tag));
    }
    assert_eq!(server.request_count(), 1);
    out
}

#[test]
fn selectable_report_uses_one_snapshot() {
    let required = r#"{"p95":{"ms":250,"mode":"required"},"p99":{"ms":2000,"mode":"required"}}"#;
    let advisory = required.replace(
        r#""ms":2000,"mode":"required""#,
        r#""ms":2000,"mode":"report""#,
    );
    for ch in [false, true] {
        for (fast, timely, plan, floor, code) in [
            (50, 90, required, 1000, 0),
            (49, 90, required, 1000, 1),
            (50, 89, required, 1000, 1),
            (50, 89, &advisory, 1000, 0),
            (50, 90, required, 1001, 3),
        ] {
            let (actual, body) = evaluate_plan(paired(fast, timely), ch, plan, floor);
            assert_eq!(actual, code, "{body}");
            assert!(body.contains("p95") && body.contains("p99") && body.contains("5xx"));
            if plan == advisory {
                assert!(body.contains("report") && body.contains("Regression"));
            }
        }
        let single = r#"{"p99":{"ms":2000,"mode":"required"}}"#;
        let (code, body) = evaluate_plan(histogram(90), ch, single, 1000);
        assert_eq!(code, 0);
        assert!(!body.contains("p95"));
        assert!(body.contains("990/1000"));
        let (code, body) = evaluate_plan(histogram(90), ch, required, 1000);
        assert_eq!(code, 3);
        assert!(body.contains("missing_deadline_bucket"));
    }
}

fn paired(fast: u64, timely: u64) -> Vec<Value> {
    let mut rows = histogram(timely);
    for mut row in histogram(fast) {
        if row["metric"]["le"] == "2.0" {
            row["metric"]["le"] = json!("0.25");
            rows.push(row);
        }
    }
    rows
}

#[test]
fn invalid_report_plan_never_queries() {
    use clap::Parser;
    use revgate::cli::{Cli, Command};
    let server = FakeImbh::serving(vec![]);
    let mut argv = vec!["revgate".to_owned()];
    argv.extend(source_args(&server, &[], false));
    let Command::Compare(args) = Cli::try_parse_from(argv).unwrap().command else {
        unreachable!()
    };
    for bad in [
        "{}",
        r#"{"p99":null}"#,
        r#"{"p95":{"ms":0,"mode":"required"}}"#,
        r#"{"p99":{"ms":250,"mode":"ignored"}}"#,
        r#"{"p95":{"ms":250,"mode":"required"},"p999":{}}"#,
        r#"{"p95":{"ms":250,"mode":"required"},"p99":null}"#,
    ] {
        assert!(rollout_report::evaluate(&args, bad).is_err());
    }
    assert_eq!(server.request_count(), 0);
    let (code, report) =
        rollout_report::evaluate(&args, r#"{"p99":{"ms":500,"mode":"required"}}"#).unwrap();
    assert_eq!(code, 4);
    assert!(report.contains("Hold promotion"));
    assert!(!report.contains(&server.url));
}

#[test]
fn invalid_snapshot_requests_fail_before_io() {
    use clap::Parser;
    use revgate::{
        aligned::{Source, read_many},
        cli::{Cli, Command, Sample},
        store::LiveQuery,
    };
    let server = FakeImbh::serving(vec![]);
    let mut argv = vec!["revgate".to_owned()];
    argv.extend(source_args(&server, &[], false));
    let Command::Compare(args) = Cli::try_parse_from(argv).unwrap().command else {
        unreachable!()
    };
    let Sample::Live(window) = args.sample(revgate::cli::now()).unwrap() else {
        unreachable!()
    };
    let (baseline, candidate) = args.given().unwrap();
    let mut q = LiveQuery {
        namespace: args.namespace,
        deployment: args.deployment,
        routes: args.routes,
        baseline,
        candidate,
        window,
    };
    let base = args.baseline_pods.unwrap();
    let cand = args.candidate_pods.unwrap();
    let endpoint = args.prometheus_url.unwrap();
    let check = |pods, query: &LiveQuery, deadlines: &[_]| {
        assert!(
            read_many(
                Source::Prometheus(&endpoint),
                &base,
                pods,
                query,
                args.timeout,
                deadlines
            )
            .is_err()
        );
        assert_eq!(server.request_count(), 0);
    };
    let normal = (250u64.try_into().unwrap(), "95".parse().unwrap());
    check(&cand, &q, &[normal; 3]);
    check(&cand, &q, &[(u64::MAX.try_into().unwrap(), normal.1)]);
    check(&base, &q, &[]);
    q.baseline = q.candidate.clone();
    check(&cand, &q, &[]);
}

#[test]
fn selector_escapes_and_scopes_without_filtering_pods() {
    let data = matrix(fixture(10000, 6)).to_string();
    let server = FakeImbh::start(move |_| (200, data.clone()));
    execute(&server, &["--route", r#"POST /pay.+"|\한"#], 3);
    let req = server.get_requests();
    let query = &req[0].1.iter().find(|(k, _)| k == "query").unwrap().1;
    assert!(
        query.contains(r#"method=~"GET",route=~"/checkout""#),
        "{query}"
    );
    assert!(!query.contains("GET|POST"), "{query}");
    assert!(
        query.contains(
            r#"method=~"POST",route=~"/pay\\x{2e}\\x{2b}\\x{22}\\x{7c}\\x{5c}\\x{d55c}""#
        ),
        "{query}"
    );
    assert!(!query.contains("pod_uid"));
}

#[test]
fn long_snapshot_queries_use_one_read_only_form() {
    let data = matrix(fixture(10000, 6)).to_string();
    let server = FakeImbh::start(move |_| (200, data.clone()));
    let path = format!("GET /{}", "(".repeat(500));
    execute(&server, &["--route", &path], 3);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let req = &requests[0];
    assert!(req.request_line.starts_with("POST /api/v1/query "));
    assert!(req.body.starts_with("query="));
    assert!(req.body.ends_with("&time=1767225600"));
    assert!(
        req.headers
            .iter()
            .any(|(k, v)| k == "content-type" && v == "application/x-www-form-urlencoded")
    );
    assert!(
        req.headers
            .iter()
            .any(|(k, v)| k == "authorization" && v == "Bearer redaction-sentinel")
    );
}

#[test]
fn selector_transport_boundary_and_unexpected_pod() {
    let data = matrix(fixture(10000, 6)).to_string();
    let server = FakeImbh::start(move |_| (200, data.clone()));
    let expected = r#"{__name__="http_requests_total",namespace="demo",deployment="checkout",revision=~"blue|green",method=~"GET",route=~"/a|/b|/checkout"}[901s]"#;
    for extra in 0..=1 {
        let a = format!("GET /a{}", "x".repeat(450));
        let b = format!("GET /b{}", "y".repeat(1024 - expected.len() - 450 + extra));
        execute(&server, &["--route", &a, "--route", &b], 3);
    }
    let lines = server.request_lines();
    assert!(lines[0].starts_with("GET "));
    assert!(lines[1].starts_with("POST "));
    let mut rows = fixture(10000, 6);
    rows[0]["metric"]["pod_uid"] = json!("unexpected");
    parity(rows, &[], 4);
}

#[test]
fn crossed_method_and_path_pairs_never_supply_an_observation() {
    let mut rows = fixture(10000, 6);
    let mut crossed = rows.clone();
    for r in &mut crossed {
        r["metric"]["method"] = json!("POST");
        r["metric"]["pod_uid"] = json!("outside");
    }
    rows.extend(crossed);
    let flags = ["--route", "POST /checkout/submit"];
    parity(rows.clone(), &flags, 3);
    let data = clickhouse_rows(rows);
    let server = FakeImbh::start(move |_| (200, data.to_string()));
    let report = execute_source(&server, &flags, 3, true);
    assert_eq!(report["routes"][0]["status"], "pass");
    assert_eq!(report["routes"][1]["status"], "inconclusive");
    let requests = server.clickhouse_queries();
    assert_eq!(requests.len(), 1);
    let query = &requests[0];
    assert!(
        query
            .sql
            .contains("revision IN ({baseline:String},{candidate:String})")
    );
    assert!(
        query
            .sql
            .contains("concat(method,' ',route) IN {routes:Array(String)}")
    );
    assert_eq!(
        query.param("routes"),
        Some("['GET /checkout','POST /checkout/submit']")
    );
    assert_eq!(query.param("baseline"), Some("blue"));
    assert_eq!(query.param("candidate"), Some("green"));
}

fn live_distribution(slow: u64, upper: u64) -> Vec<Value> {
    let mut rows = Vec::new();
    for (rev, pod, n) in [
        ("blue", "a", 9000),
        ("blue", "b", 1000),
        ("green", "c", 9000),
        ("green", "d", 1000),
    ] {
        for status in ["other", "5xx"] {
            let total = if status == "other" { n } else { 0 };
            let mut count = series(rev, pod, status, total);
            rows.push(count.clone());
            count["metric"]["__name__"] = json!("http_request_duration_seconds_count");
            rows.push(count);
            for ms in [0, 100, 101, 109, 110, 111, 112, 120, 2000, u64::MAX] {
                let fast = if rev == "blue" { 101 } else { 110 };
                let k = if ms < fast {
                    0
                } else if pod == "d" && ms < upper {
                    total.saturating_sub(slow)
                } else {
                    total
                };
                let mut bucket = series(rev, pod, status, total);
                for (i, point) in bucket["values"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .enumerate()
                {
                    point[1] = json!((100 + (total * i as u64 / 15).min(k)).to_string());
                }
                bucket["metric"]["__name__"] = json!("http_request_duration_seconds_bucket");
                bucket["metric"]["le"] = if ms == u64::MAX {
                    json!("+Inf")
                } else {
                    json!(format!("{}.{:03}", ms / 1000, ms % 1000))
                };
                rows.push(bucket);
            }
        }
    }
    rows
}

#[test]
fn live_percentiles_weight_requests_and_keep_deadlines_independent() {
    let flags = [
        "--require-p95-increase-pct",
        "10",
        "--max-p99-increase-pct",
        "10",
        "--deadline-ms",
        "2000",
        "--min-within-pct",
        "99",
    ];
    let rows = live_distribution(400, 120);
    let server = FakeImbh::start(move |_| (200, matrix(rows.clone()).to_string()));
    let report = execute(&server, &flags, 1);
    assert_eq!(server.get_requests().len(), 1);
    assert_eq!(report["deadline"]["status"], "pass");
    let p = &report["policy"]["percentiles"];
    assert_eq!(p[0]["status"], "pass");
    assert_eq!(p[1]["status"], "regression");
    assert_eq!(p[1]["candidate_count"], 10000);
    assert_eq!(p[1]["baseline_bounds_ms"], json!([100, 101]));
    assert_eq!(p[1]["candidate_bounds_ms"], json!([112, 120]));
    assert!(p[1]["increase_pct"].is_null());
    parity(live_distribution(400, 120), &flags, 1);
}

#[test]
fn live_percentiles_hold_on_ambiguous_and_unbounded_tails() {
    for (slow, upper, code, reason) in [
        (100, 120, 0, "within_limit"),
        (101, 111, 3, "ambiguous_bounds"),
        (101, u64::MAX, 3, "unbounded_tail"),
        (101, 120, 1, "above_limit"),
    ] {
        let flags = ["--max-p99-increase-pct", "10"];
        let rows = live_distribution(slow, upper);
        let report = check(matrix(rows.clone()), &flags, code);
        assert_eq!(report["policy"]["percentiles"][0]["reason"], reason);
        parity(rows, &flags, code);
    }
    parity(
        live_distribution(101, 111),
        &["--report-p99-increase-pct", "10"],
        0,
    );
}
#[test]
fn live_percentiles_require_matching_complete_buckets() {
    let flags = ["--require-p95-increase-pct", "10"];
    for idx in [1, 3, 11] {
        let mut rows = live_distribution(0, 110);
        rows.remove(idx);
        parity(rows, &flags, 3);
    }
    let mut rows = live_distribution(0, 110);
    rows[1]["values"][15][1] = json!("9999");
    parity(rows, &flags, 4);
}

#[test]
fn live_percentiles_verify_support_exclusions_and_zero_baselines() {
    use revgate::domain::{Histogram, Observation};
    use revgate::verdict::{Kind, Percentiles};
    let mut obs = Observation::from_spans(&"blue".parse().unwrap(), &"green".parse().unwrap(), &[]);
    let checks = Percentiles {
        p95: Some(("10".parse().unwrap(), true)),
        p99: Some(("20".parse().unwrap(), true)),
    };
    let dist = |n, zero| Histogram::from([(0, zero), (100, zero), (101, n), (u64::MAX, n)]);
    for (n, code) in [
        (71, Kind::Inconclusive),
        (72, Kind::Pass),
        (367, Kind::Pass),
        (368, Kind::Pass),
    ] {
        obs.baseline.observed = n + 2;
        obs.baseline.http_5xx = 2;
        obs.candidate.observed = n + 1;
        obs.candidate.http_5xx = 1;
        let run = |b, c, floor: u64| checks.live(&obs, floor.try_into().unwrap(), &Ok((b, c)));
        let same = run(dist(n, 0), dist(n, 0), 1);
        assert_eq!(same[0].kind, code);
        assert_eq!(same[0].baseline_count, n);
        assert_eq!(same[0].candidate_count, n);
        assert_eq!(
            same[1].kind,
            if n < 368 {
                Kind::Inconclusive
            } else {
                Kind::Pass
            }
        );
        assert_eq!(
            run(dist(n, 0), dist(n, 0), n + 2)[0].kind,
            Kind::Inconclusive
        );
        for (b, c) in [(n, n + 1), (n + 1, n)] {
            assert_eq!(
                run(dist(b, 0), dist(c, 0), 1)[0].reason,
                "incomplete_population"
            );
        }
        if n == 368 {
            assert_eq!(run(dist(n, n), dist(n, n), 1)[1].reason, "both_zero");
            assert_eq!(run(dist(n, n), dist(n, 0), 1)[1].reason, "zero_baseline");
            assert_eq!(run(dist(n, 0), dist(n, n), 1)[1].kind, Kind::Pass);
        }
    }
}

#[test]
fn live_percentiles_check_bucket_coverage_and_rate_status() {
    let flags = [
        "--deadline-ms",
        "2000",
        "--min-within-pct",
        "99",
        "--max-p99-increase-pct",
        "10",
    ];
    let rows = live_distribution(400, 120);
    let report = check(matrix(rows), &flags, 1);
    assert_eq!(report["deadline"]["rate_status"], "pass");
    let flags = ["--max-p99-increase-pct", "10"];
    for (finite, reason) in [(true, "ambiguous_bounds"), (false, "incompatible_buckets")] {
        let mut rows = live_distribution(0, 110);
        rows.retain(|r| {
            let le = &r["metric"]["le"];
            le.is_null() || le == "+Inf" || (finite && le == "2.000")
        });
        let report = check(matrix(rows), &flags, 3);
        assert_eq!(report["policy"]["percentiles"][0]["reason"], reason);
    }
    let mut rows = live_distribution(0, 110);
    rows[4]["values"].as_array_mut().unwrap().remove(1);
    parity(rows, &flags, 3);
    let mut rows = live_distribution(0, 110);
    rows[5]["values"][8][1] = json!("0");
    parity(rows, &flags, 3);
    parity(
        live_distribution(0, 110),
        &[
            "--route",
            "GET /missing",
            "--require-p95-increase-pct",
            "10",
        ],
        3,
    );
}

#[test]
fn live_percentiles_refuse_unaligned_sources_before_reading() {
    let server = FakeImbh::serving(vec![]);
    let mut args = source_args(&server, &["--max-p99-increase-pct", "10"], false);
    for flag in ["--prometheus-url", "--baseline-pods", "--candidate-pods"] {
        let i = args.iter().position(|a| a == flag).unwrap();
        args.drain(i..i + 2);
    }
    args.extend(["--imbh-url".to_owned(), server.url.clone()]);
    let out = run_with_env(&args, &[]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(server.request_count(), 0);
}

#[test]
fn exact_mixed_route_snapshot_guards_the_minute_grid() {
    let server = FakeImbh::start(|_| (200, matrix(vec![]).to_string()));
    execute(
        &server,
        &[
            "--route",
            "GET /checkout/submit",
            "--route",
            "POST /checkout/submit",
            "--max-p99-increase-pct",
            "20",
        ],
        3,
    );
    let req = server.get_requests();
    assert_eq!(req.len(), 1);
    let query = &req[0].1.iter().find(|(k, _)| k == "query").unwrap().1;
    let prefix = r#"{__name__=~"http_requests_total|http_request_duration_seconds_(count|bucket)",namespace="demo",deployment="checkout",revision=~"blue|green""#;
    let get = format!(r#"{prefix},method=~"GET",route=~"/checkout|/checkout/submit"}}"#);
    let post = format!(r#"{prefix},method=~"POST",route=~"/checkout/submit"}}"#);
    for selector in [get, post] {
        assert!(
            query.contains(&format!("last_over_time({selector}[1ms])")),
            "{query}"
        );
        assert!(
            query.contains(&format!(
                "last_over_time({selector}[59999ms] offset -29999ms)"
            )),
            "{query}"
        );
    }
    assert!(query.contains("vector(time() % 60) == 0"), "{query}");
    assert!(query.contains("vector(time() % 60) != 0"), "{query}");
    assert!(query.ends_with("[901s:30s]"), "{query}");
    assert!(!query.contains("pod_uid"));
}

#[test]
fn common_paths_across_methods_keep_the_raw_selector() {
    let server = FakeImbh::start(|_| (200, matrix(vec![]).to_string()));
    execute(
        &server,
        &[
            "--route",
            "POST /checkout",
            "--route",
            "GET /checkout/submit",
            "--route",
            "POST /checkout/submit",
        ],
        3,
    );
    let requests = server.get_requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].1.contains(&("query".into(),r#"{__name__="http_requests_total",namespace="demo",deployment="checkout",revision=~"blue|green",method=~"GET|POST",route=~"/checkout|/checkout/submit"}[901s]"#.into())));
}

#[test]
fn mixed_method_gap_markers_never_replace_missing_samples() {
    for extra in [false, true] {
        let mut rows = fixture(10000, 6);
        let mut other = rows.clone();
        for row in &mut other {
            row["metric"]["method"] = json!("POST");
            row["metric"]["route"] = json!("/checkout/submit");
        }
        let points = other[1]["values"].as_array_mut().unwrap();
        if !extra {
            points.remove(1);
        }
        points.insert(1, json!([END - 870, "101"]));
        rows.extend(other);
        let report = check(matrix(rows), &["--route", "POST /checkout/submit"], 3);
        assert_eq!(report["routes"][0]["status"], "pass");
        assert_eq!(report["routes"][1]["coverage"]["reason"], "scrape_gap");
    }
}

fn profile(server: &FakeImbh, kind: &str, tenant: &str, exit: i32) -> Value {
    let mut env = vec![
        ("REVGATE_PROMETHEUS_PROFILE", kind),
        ("REVGATE_PROMETHEUS_TOKEN", "redaction-sentinel"),
    ];
    if !tenant.is_empty() {
        env.push(("REVGATE_METRICS_TENANT", tenant))
    }
    let output = run_with_env(&source_args(server, &[], false), &env);
    assert_eq!(output.status.code(), Some(exit), "{kind}: {output:?}");
    for stream in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(stream).contains("redaction-sentinel"))
    }
    common::json_stdout(&output, &serde_json::from_str(COMPARE_SCHEMA).unwrap())
}
#[test]
fn profiles_select_raw_complete_reads_and_enforce_tenant_boundaries() {
    let mut data = matrix(fixture(10000, 6));
    let srv = FakeImbh::with_header("", data.to_string());
    let golden = execute(&srv, &[], 0);
    assert_eq!(profile(&srv, "thanos", "", 0), golden);
    let (_, q) = &srv.get_requests()[1];
    for (k, v) in [
        ("dedup", "true"),
        ("partial_response", "false"),
        ("max_source_resolution", "0"),
    ] {
        assert!(q.contains(&(k.into(), v.into())), "{k}")
    }
    assert_eq!(profile(&srv, "victoriametrics", "17", 0), golden);
    profile(&srv, "mimir", "org-a", 4);
    data["isPartial"] = json!(false);
    let vm = FakeImbh::with_header("", data.to_string());
    assert_eq!(profile(&vm, "victoriametrics", "17", 0), golden);
    let req = &vm.get_requests()[0];
    assert_eq!(req.0, "/select/17/prometheus/api/v1/query");
    assert!(
        req.1
            .contains(&("deny_partial_response".into(), "1".into()))
    );
    data["isPartial"] = json!(true);
    profile(
        &FakeImbh::with_header("", data.to_string()),
        "victoriametrics",
        "17",
        4,
    );
    let mimir = FakeImbh::with_header(
        "X-Scope-OrgID: org-a\r\n",
        matrix(fixture(10000, 6)).to_string(),
    );
    assert_eq!(profile(&mimir, "mimir", "org-a", 0), golden);
    assert_eq!(mimir.get_requests()[0].0, "/prometheus/api/v1/query");
    assert!(
        mimir.requests.lock().unwrap()[0]
            .headers
            .contains(&("x-scope-orgid".into(), "org-a".into()))
    );
    profile(&mimir, "mimir", "org-b", 4);
}
#[test]
fn profiles_refuse_ambiguous_selection_before_io() {
    let srv = FakeImbh::with_header("", matrix(fixture(10000, 6)).to_string());
    for (kind, id) in [
        ("unknown", ""),
        ("mimir", ""),
        ("mimir", "a|b"),
        ("mimir", "../tenant"),
        ("victoriametrics", "a"),
        ("victoriametrics", ""),
        ("thanos", "7"),
        ("prometheus", "a"),
    ] {
        profile(&srv, kind, id, 4);
    }
    assert_eq!(srv.request_count(), 0);
}

#[test]
fn profiles_preserve_counts_and_reject_incomplete_responses() {
    for (kind, id) in [("victoriametrics", "17"), ("mimir", "org"), ("thanos", "")] {
        let server = |v: Value| {
            FakeImbh::with_header(
                if kind == "mimir" {
                    "X-Scope-OrgID: org\r\n"
                } else {
                    ""
                },
                v.to_string(),
            )
        };
        for (n, f, code) in [(10000, 6, 0), (10000, 9, 1), (9999, 6, 3)] {
            let data = matrix(fixture(n, f));
            assert_eq!(
                profile(&server(data.clone()), kind, id, code),
                check(data, &[], code)
            );
        }
        for index in 0..7 {
            let mut data = matrix(fixture(10000, 6));
            match index {
                0 => data["warnings"] = json!(["partial"]),
                1 => data["infos"] = json!(["dropped"]),
                2 => data["data"]["result"][0]["histograms"] = json!([]),
                3 => {
                    let duplicate = data["data"]["result"][0].clone();
                    data["data"]["result"]
                        .as_array_mut()
                        .unwrap()
                        .push(duplicate);
                }
                4 => data["data"]["result"][1]["values"][3][1] = json!("0"),
                5 => data["data"]["result"][1]["values"][3][0] = json!(END - 719),
                _ => {
                    data["data"]["result"][1]["values"]
                        .as_array_mut()
                        .unwrap()
                        .remove(4);
                }
            }
            profile(&server(data), kind, id, if index < 4 { 4 } else { 3 });
        }
    }
}
#[test]
fn profiles_restrict_extended_metadata_and_proxy_trust() {
    let mut body = matrix(fixture(10000, 6));
    body["data"]["analysis"] = json!({});
    let s = FakeImbh::with_header("", body.to_string());
    profile(&s, "thanos", "", 0);
    execute(&s, &[], 4);
    body["data"]["analysis"] = json!({"warnings":["partial"]});
    profile(
        &FakeImbh::with_header("", body.to_string()),
        "thanos",
        "",
        4,
    );
    let mut body = matrix(fixture(10000, 6));
    body["isPartial"] = json!(false);
    profile(
        &FakeImbh::with_header("", body.to_string()),
        "thanos",
        "",
        4,
    );
    let s = FakeImbh::with_header(
        "X-Scope-OrgID: team\r\nX-Scope-OrgID: team\r\n",
        matrix(fixture(10000, 6)).to_string(),
    );
    let out = run_with_env(
        &source_args(&s, &[], false),
        &[
            ("REVGATE_PROMETHEUS_PROFILE", "mimir"),
            ("REVGATE_METRICS_TENANT", "team"),
        ],
    );
    assert_eq!(out.status.code(), Some(4));
    assert_eq!(s.request_count(), 0);
    profile(&s, "mimir", "team", 4);
    profile(&s, "victoriametrics", "01", 4);
    assert_eq!(s.request_count(), 1);
}

#[path = "../examples/collector.rs"]
#[allow(dead_code)]
mod collector;

fn export_fixture(source: &str, fast: u64) -> Value {
    let attr = |key: &str, value: &str| json!({"key":key,"value":{"stringValue":value}});
    let (name, unit, bound) = match source {
        "otel" => ("http.server.request.duration", "s", 2),
        "legacy" => ("http.server.duration", "ms", 2000),
        _ => ("istio_request_duration_milliseconds", "ms", 2000),
    };
    let mut groups = vec![];
    for (rev, pod, total, k) in [
        ("blue", "a", 900, 900),
        ("blue", "b", 100, 100),
        ("green", "c", 900, 900),
        ("green", "d", 100, fast),
    ] {
        let mut points = vec![];
        for i in 0..=15 {
            for code in ["200", "500"] {
                let n = if code == "200" { total * i / 15 } else { 0 };
                let mut attrs = vec![
                    attr("http.request.method", "GET"),
                    attr("http.route", "/checkout"),
                    json!({"key":"http.response.status_code","value":{"intValue":code}}),
                ];
                if source == "istio" {
                    attrs.push(attr("reporter", "destination"));
                }
                points.push(json!({"attributes":attrs,"startTimeUnixNano":((END-960)*1000000000).to_string(),"timeUnixNano":((END-900+i*60)*1000000000).to_string(),"explicitBounds":[bound],"bucketCounts":[(100+n.min(k)).to_string(),n.saturating_sub(k).to_string()],"count":(100+n).to_string()}));
            }
        }
        groups.push(json!({"resource":{"attributes":[attr("k8s.namespace.name","demo"),attr("k8s.deployment.name","checkout"),attr("revgate.revision",rev),attr("k8s.pod.uid",pod)]},"scopeMetrics":[{"metrics":[{"name":name,"unit":unit,"histogram":{"aggregationTemporality":2,"dataPoints":points}}]}]}));
    }
    json!({"plan":{"namespace":"demo","deployment":"checkout","method":"GET","route":"/checkout","baseline":"blue","candidate":"green","baseline_pods":["a","b"],"candidate_pods":["c","d"],"expected":1000,"start":END-900,"end":END,"source":source},"export":{"resourceMetrics":groups}})
}
#[test]
fn collector_preflight_matches_both_aligned_stores() {
    for source in ["otel", "legacy", "istio"] {
        for (fast, code) in [(90, 0), (89, 1)] {
            let data = export_fixture(source, fast);
            let rows = collector::normalize(&data.to_string()).unwrap();
            assert_eq!(
                latency(rows.clone(), "99", &[], code),
                latency(histogram(fast), "99", &[], code)
            );
            parity(
                rows,
                &["--deadline-ms", "2000", "--min-within-pct", "99"],
                code,
            );
        }
    }
}
#[test]
fn collector_rejects_incomplete_mixed_and_ambiguous_exports() {
    let data = export_fixture("istio", 90);
    let m = "/export/resourceMetrics/0/scopeMetrics/0/metrics/0";
    for (field, value) in [
        ("name", json!("http.client.request.duration")),
        ("unit", json!("s")),
        ("histogram/aggregationTemporality", json!(1)),
        ("histogram/dataPoints/2/startTimeUnixNano", json!("42")),
        (
            "histogram/dataPoints/2/attributes/3/value/stringValue",
            json!("source"),
        ),
        ("histogram/dataPoints/2/count", json!("888")),
        ("histogram/dataPoints/2/timeUnixNano", json!("1")),
        ("histogram/dataPoints/2/bucketCounts", json!(["1"])),
        ("histogram/dataPoints/2/explicitBounds", json!([0.001])),
        ("histogram/dataPoints/2/flags", json!(1)),
    ] {
        let mut bad = data.clone();
        if field.ends_with("flags") {
            bad.pointer_mut(&format!("{m}/histogram/dataPoints/2"))
                .unwrap()["flags"] = value;
        } else {
            *bad.pointer_mut(&format!("{m}/{field}")).unwrap() = value;
        }
        assert!(collector::normalize(&bad.to_string()).is_err(), "{field}");
    }
    for path in [
        "/export/resourceMetrics",
        "/export/resourceMetrics/0/resource/attributes",
        "/export/resourceMetrics/0/scopeMetrics/0/metrics/0/histogram/dataPoints",
    ] {
        let mut partial = data.clone();
        partial
            .pointer_mut(path)
            .unwrap()
            .as_array_mut()
            .unwrap()
            .pop();
        assert!(
            collector::normalize(&partial.to_string()).is_err(),
            "{path}"
        );
    }
    let mut retry = data.clone();
    let groups = retry["export"]["resourceMetrics"].as_array_mut().unwrap();
    groups.push(groups[0].clone());
    assert_eq!(
        collector::normalize(&retry.to_string()).unwrap(),
        collector::normalize(&data.to_string()).unwrap()
    );
    retry["export"]["resourceMetrics"][4]["scopeMetrics"][0]["metrics"][0]["histogram"]["dataPoints"]
        [0]["bucketCounts"] = json!(["99", "1"]);
    assert!(collector::normalize(&retry.to_string()).is_err());
}

#[test]
fn collector_fails_closed_on_unsupported_histograms_and_restarts() {
    let data = export_fixture("otel", 90);
    let key = "/export/resourceMetrics/0/scopeMetrics/0/metrics/0";
    for kind in ["exponentialHistogram", "nativeHistogram"] {
        let mut bad = data.clone();
        let metric = bad.pointer_mut(key).unwrap().as_object_mut().unwrap();
        let h = metric.remove("histogram").unwrap();
        metric.insert(kind.to_string(), h);
        assert!(collector::normalize(&bad.to_string()).is_err());
    }
    for (k, v) in [
        ("startTimeUnixNano", json!("123")),
        ("explicitBounds", json!([2.0001])),
        ("explicitBounds", json!([2, 2])),
        ("bucketCounts", json!(["2", "2"])),
    ] {
        let mut bad = data.clone();
        bad.pointer_mut(&format!("{key}/histogram/dataPoints/4"))
            .unwrap()[k] = v;
        assert!(collector::normalize(&bad.to_string()).is_err());
    }
    let mut reset = data.clone();
    let point = reset
        .pointer_mut(&format!("{key}/histogram/dataPoints/6"))
        .unwrap();
    point["bucketCounts"] = json!(["1", "0"]);
    point["count"] = json!("1");
    assert_eq!(
        collector::normalize(&reset.to_string()).unwrap_err(),
        "counter_reset"
    );
    let mut missing = data.clone();
    missing
        .pointer_mut(&format!("{key}/histogram/dataPoints/2"))
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("count");
    assert_eq!(
        collector::normalize(&missing.to_string()).unwrap_err(),
        "invalid_population"
    );
    let mut short = data;
    short["plan"]["expected"] = json!(1001);
    assert_eq!(
        collector::normalize(&short.to_string()).unwrap_err(),
        "partial_run"
    );
}

#[path = "../examples/windows/decision.rs"]
mod windows;

#[test]
fn sustained_counter_replay() {
    let mut outcomes = Vec::new();
    for ch in [false, true] {
        let mut frozen = Vec::new();
        for (i, f) in [6, 6, 9, 9].into_iter().enumerate() {
            let mut rows = fixture(10000, f);
            let offset = i as u64 * 900;
            for row in &mut rows {
                for point in row["values"].as_array_mut().unwrap() {
                    point[0] = json!(point[0].as_u64().unwrap() + offset);
                }
            }
            let data = if ch {
                clickhouse_rows(rows)
            } else {
                matrix(rows)
            };
            let server = FakeImbh::start(move |_| (200, data.to_string()));
            let mut args = source_args(&server, &[], ch);
            let until = args.iter_mut().find(|v| v.ends_with("00:00:00Z")).unwrap();
            *until = format!("2026-01-01T00:{:02}:00Z", i * 15);
            let out = run_with_env(
                &args,
                &[
                    ("REVGATE_PROMETHEUS_TOKEN", "test"),
                    ("REVGATE_CLICKHOUSE_PASSWORD", "test"),
                ],
            );
            assert_eq!(
                out.status.code(),
                Some(if f == 6 { 0 } else { 1 }),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let r: Value = serde_json::from_slice(&out.stdout).unwrap();
            let end = END + offset;
            frozen.push(json!({"start":end-900,"end":end,"ready":end,"quality":r["coverage"]["reason"],
                "baseline":r["baseline"]["observed"],"candidate":r["candidate"]["observed"],"http_5xx":r["candidate"]["http_5xx"]}));
        }
        let data = json!({"start":END-900,"warmup":0,"width":900,"count":4,"max_wait":3700,"now":END+2700,
        "routes":[{"route":"GET /checkout","min":10000,"candidate_bps":5000,"tolerance_bps":0,
        "budget_ppm":100,"consecutive":2,"short":2,"short_limit":9,"long_limit":7,"windows":frozen}]});
        let result = windows::evaluate(&data.to_string()).unwrap();
        assert_eq!(result["status"], "regression", "{result}");
        outcomes.push(result);
    }
    assert_eq!(outcomes[0], outcomes[1]);
}
