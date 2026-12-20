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
fn source_args(server: &FakeImbh, extra: &[&str]) -> Vec<String> {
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
    args
}
fn execute(server: &FakeImbh, extra: &[&str], code: i32) -> Value {
    let args = source_args(server, extra);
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

#[test]
fn mutation_trusted_origins_with_and_without_tls() {
    use revgate::prometheus::Endpoint;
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
    use revgate::prometheus::Pods;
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
    let mut args = source_args(&server, &[]);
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
            &source_args(&server, &[]),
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
        r#"{__name__="http_requests_total",namespace="demo",deployment="checkout"}[901s]"#.into()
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
        check(matrix(rows), &[], 4);
    }
    let mut rows = fixture(10000, 6);
    rows[0]["values"][15][1] = json!("9007199254740992");
    check(matrix(rows), &[], 4);
    for idx in [1, 3] {
        let mut rows = fixture(10000, 6);
        rows.push(histogram(90).remove(idx));
        check(matrix(rows), &[], 4);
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
        latency(rows, "99", &[], code);
    }
}

#[test]
fn mutation_series_and_response_size_limits() {
    {
        let mut rows = fixture(10000, 6);
        let mut unused = rows[0].clone();
        unused["metric"]["namespace"] = json!("unrelated");
        unused["values"] = json!([]);
        rows.resize(4096, unused.clone());
        for code in [0, 4] {
            let data = matrix(rows.clone());
            let body = data.to_string();
            let server = FakeImbh::start(move |_| (200, body.clone()));
            execute(&server, &[], code);
            rows.push(unused.clone());
        }
        let data = matrix(fixture(10000, 6));
        let body = data.to_string();
        let server = FakeImbh::start(move |i| {
            let mut padded = body.clone();
            padded.extend(std::iter::repeat_n(' ', 16_777_216 + i - padded.len()));
            (200, padded)
        });
        execute(&server, &[], 0);
        execute(&server, &[], 4);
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
        let out = run_with_env(&source_args(&server, &flags), &[]);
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
    for (flag, value) in [("--until", "2026-01-01T00:00:01Z"), ("--live", "901s")] {
        let mut args = source_args(&server, &[]);
        let index = args.iter().position(|arg| arg == flag).unwrap();
        args[index + 1] = value.into();
        let output = run_with_env(&args, &[]);
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{error}");
        assert!(error.contains("whole-minute"), "{error}");
    }
    assert_eq!(server.request_count(), 0);
}
