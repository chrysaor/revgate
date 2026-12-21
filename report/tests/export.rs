use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};

fn export(input: &str, ok: bool) -> Vec<String> {
    let dir = std::env::temp_dir().join(format!(
        "report-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    fs::create_dir(&dir).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_revgate-report"))
        .current_dir(&dir)
        .args([
            "-",
            "--html",
            "out.html",
            "--markdown",
            "out.md",
            "--json",
            "out.json",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    assert_eq!(child.wait().unwrap().success(), ok);
    let mut files = vec![];
    for name in ["out.html", "out.md", "out.json"] {
        let path = dir.join(name);
        assert_eq!(path.exists(), ok);
        if ok {
            files.push(fs::read_to_string(path).unwrap());
        }
    }
    fs::remove_dir_all(dir).unwrap();
    files
}

#[test]
fn released_results_are_rendered_offline() {
    for input in [include_str!("v0.6.0.json"), include_str!("v0.7.0.json")] {
        let files = export(input, true);
        for f in &files {
            for word in ["regression", "64b8d95f77", "75bc9649b6", "100", "5xx", "pp"] {
                assert!(f.contains(word), "{word}");
            }
            assert!(!f.contains("4bf92f35"));
        }
        assert!(files[0].contains("@media print"));
        assert!(files[0].contains("viewport"));
        assert!(files[0].contains("default-src 'none'"));
        assert_eq!(
            serde_json::from_str::<Value>(&files[2]).unwrap()["status"],
            "regression"
        );
    }
}

#[test]
fn invalid_or_partial_inputs_create_nothing() {
    for input in [
        "",
        "{",
        "{}",
        "{\"schema_version\":1,\"status\":\"pass\"}",
        "{\"source\":\"pipeline\",\"v\":2,\"status\":\"pass\"}",
        &include_str!("v0.6.0.json").replace("\"schema_version\": 1", "\"schema_version\": 3"),
    ] {
        export(input, false);
    }
}

#[test]
fn hostile_routes_and_errors_are_never_interpreted() {
    let mut data: Value = serde_json::from_str(include_str!("v0.7.0.json")).unwrap();
    data["routes"] = Value::Array(
        (0..32)
            .map(|i| {
                let mut route = data["routes"][1].clone();
                route["route"] = json!(format!("GET /{i}<script>![x](https://bad)?token=SECRET"));
                route
            })
            .collect(),
    );
    for f in export(&data.to_string(), true) {
        assert!(!f.contains("SECRET") && !f.contains("<script") && !f.contains("https://bad"));
        assert!(f.contains("Route 32"));
    }
    for status in ["cluster_failed", "query_failed"] {
        for f in export(
            &json!({"schema_version":1,"status":status,"error":"Bearer SECRET"}).to_string(),
            true,
        ) {
            assert!(f.contains(status) && !f.contains("SECRET"));
        }
    }
}

#[test]
fn pipeline_reports_keep_advisory_checks_and_missing_values() {
    let mut v = json!({"v":2,"source":"pipeline","status":"pass","window":{"run":"x","start":1,"end":2},"history":null,"run":"x","profile":"east","route":"GET /cart","floor":5,"max_age_s":10,"max_delta_pp":"1","baseline":{"revision":"blue","observed":7,"http_5xx":0},"candidate":{"revision":"green","observed":7,"http_5xx":0},"percentiles":[{"percentile":99,"required":false,"status":"inconclusive","reason":"insufficient_samples","max_increase_pct":10,"baseline_count":7,"candidate_count":7,"baseline_ns":null,"candidate_ns":null,"increase_pct":null}]});
    for status in ["pass", "regression", "inconclusive"] {
        v["status"] = json!(status);
        for f in export(&v.to_string(), true) {
            for word in [
                status,
                "advisory",
                "insufficient_samples",
                "missing",
                "p99",
                "pipeline",
                "east",
                "10",
            ] {
                assert!(f.contains(word), "{word}");
            }
        }
    }
    export(
        r#"{"v":2,"source":"pipeline","status":"inconclusive"}"#,
        true,
    );
    v["percentiles"][0]
        .as_object_mut()
        .unwrap()
        .remove("reason");
    export(&v.to_string(), false);
}

#[test]
fn file_input_and_publication_failures_preserve_prior_files() {
    let dir = std::env::temp_dir().join(format!("report-existing-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let src = dir.join("result.json");
    fs::write(&src, include_str!("v0.7.0.json")).unwrap();
    let run = |path: &str| {
        Command::new(env!("CARGO_BIN_EXE_revgate-report"))
            .current_dir(&dir)
            .args(["result.json", "--html", path])
            .output()
            .unwrap()
    };
    assert_eq!(run("missing/out.html").status.code(), Some(5));
    assert!(run("out.html").status.success());
    let saved = fs::read(dir.join("out.html")).unwrap();
    assert_eq!(run("out.html").status.code(), Some(5));
    assert_eq!(saved, fs::read(dir.join("out.html")).unwrap());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn live_bounds_are_estimates_with_explicit_units() {
    let mut v: Value = serde_json::from_str(include_str!("v0.6.0.json")).unwrap();
    v["live"] =
        json!({"start":"2026-01-01T01:00:00.000000000Z","end":"2026-01-01T02:00:00.000000000Z"});
    v["rate_from"] = json!("clickhouse");
    v["policy"] = json!({"relative":"regression","baseline":"unchecked","candidate":"unchecked","ceiling_pct":null,"percentiles":[{"percentile":95,"required":true,"status":"inconclusive","reason":"ambiguous_bounds","max_increase_pct":10,"baseline_count":100,"candidate_count":100,"baseline_ns":null,"candidate_ns":null,"increase_pct":null,"baseline_bounds_ms":[1,2],"candidate_bounds_ms":[2,4]}]});
    for f in export(&v.to_string(), true) {
        for s in [
            "estimated baseline bounds ms",
            "p95",
            "required",
            "clickhouse",
            "ambiguous_bounds",
            "UTC",
        ] {
            assert!(f.contains(s), "{s}");
        }
    }
}

#[test]
fn unknown_fields_and_malformed_metadata_are_rejected() {
    let v: Value = serde_json::from_str(include_str!("v0.6.0.json")).unwrap();
    for (k, value) in [
        ("extra", json!(true)),
        ("live", json!({"start":"<script>","end":"SECRET"})),
        ("warnings", json!(["unrecognized"])),
        ("gate", json!({"action":"undo"})),
        ("max_p95_increase_pct", json!(1)),
        ("delta_pp", json!("12")),
    ] {
        let mut data = v.clone();
        data[k] = value;
        export(&data.to_string(), false);
    }
    export(
        &include_str!("v0.6.0.json").replacen('{', "{\"status\":\"pass\",", 1),
        false,
    );
}

#[test]
fn release_gate_and_held_results_retain_the_saved_decision() {
    let mut data: Value = serde_json::from_str(include_str!("v0.6.0.json")).unwrap();
    data["gate"] = json!({"action":"undo","dry_run":false,"applied":true,"requests":{"requested":200,"sent":200,"answered":200}});
    for f in export(&data.to_string(), true) {
        assert!(f.contains("undo") && f.contains("regression"));
    }
    for k in [
        "gate",
        "delta_pp",
        "resolution_pp",
        "interval_pp",
        "warnings",
    ] {
        data.as_object_mut().unwrap().remove(k);
    }
    data["status"] = json!("inconclusive");
    data["reason"] = json!("insufficient_spans");
    data["candidate"]["observed"] = json!(90);
    for f in export(&data.to_string(), true) {
        assert!(f.contains("insufficient_spans") && f.contains("inconclusive"));
    }
}

#[test]
fn interrupted_staging_is_never_published() {
    let dir = std::env::temp_dir().join(format!("report-interrupt-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_revgate-report"))
        .current_dir(&dir)
        .args(["-", "--html", "result"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let staging = dir.join(format!(".revgate-report-{}.tmp", child.id()));
    fs::write(&staging, "partial").unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(include_bytes!("v0.7.0.json"))
        .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(5));
    assert!(!dir.join("result").exists());
    assert_eq!(fs::read_to_string(staging).unwrap(), "partial");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn exported_formats_retain_interval_and_markdown_structure() {
    let files = export(include_str!("v0.6.0.json"), true);
    assert!(files[1].starts_with("# revgate · regression"));
    assert!(files[1].contains("**Estimated interval (pp) low**"));
    assert!(files[1].contains("**Reason** `missing`"));
    assert!(files[1].contains("**Status** `regression`"));
    assert!(files[1].contains("**warnings** `allowance_within_chance`"));
}

#[test]
fn schema_bounds_reject_out_of_range_and_accept_large_unsigned_integers() {
    let original: Value = serde_json::from_str(include_str!("v0.6.0.json")).unwrap();
    for (path, v) in [
        ("/resolution_pp", json!(0)),
        ("/interval_pp/high", json!(101)),
        ("/interval_pp/low", json!(-101)),
        ("/evidence/0/http_status", json!(499)),
        ("/warnings", json!(vec!["few_spans_for_p95"; 4])),
    ] {
        let mut data = original.clone();
        *data.pointer_mut(path).unwrap() = v;
        export(&data.to_string(), false);
    }
    let mut data = original;
    data["candidate"]["observed"] = json!(u64::MAX);
    let files = export(&data.to_string(), true);
    assert!(files[1].contains(&u64::MAX.to_string()));
}

#[test]
fn labels_reject_secrets_and_control_characters_at_the_length_boundary() {
    for (input, expected) in [
        ("".to_owned(), "redacted".to_owned()),
        ("line\nbreak".to_owned(), "redacted".to_owned()),
        ("<script>".to_owned(), "redacted".to_owned()),
        ("bearer abc".to_owned(), "redacted".to_owned()),
        ("ok".repeat(256), "ok".repeat(256)),
        ("z".repeat(513), "redacted".to_owned()),
    ] {
        let mut data: Value = serde_json::from_str(include_str!("v0.6.0.json")).unwrap();
        data["candidate"]["revision"] = json!(input);
        let files = export(&data.to_string(), true);
        assert!(files[1].contains(&format!("**Candidate** `{expected} ·")));
    }
}

#[test]
fn exact_input_limit_and_output_collisions_are_checked_before_writing() {
    let dir = std::env::temp_dir().join(format!("report-limit-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_revgate-report"))
            .current_dir(&dir)
            .arg("in")
            .args(args)
            .output()
            .unwrap()
            .status
            .code()
    };
    let mut data = include_bytes!("v0.6.0.json").to_vec();
    data.resize(8_388_608, b' ');
    fs::write(dir.join("in"), &data).unwrap();
    for args in [
        ["--html", "out", "--markdown", "out"],
        ["--json", "out", "--json", "other"],
    ] {
        assert_eq!(run(&args), Some(2));
        assert!(!dir.join("out").exists());
        assert!(!dir.join("other").exists());
    }
    assert_eq!(run(&["--csv", "unknown"]), Some(2));
    assert!(!dir.join("unknown").exists());
    assert_eq!(run(&["--html", "exact"]), Some(0));
    data.push(b' ');
    fs::write(dir.join("in"), data).unwrap();
    assert_eq!(run(&["--html", "oversized"]), Some(2));
    assert!(!dir.join("oversized").exists());
    fs::remove_dir_all(dir).unwrap();
}
