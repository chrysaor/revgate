#![cfg(feature = "policy")]
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

fn plan() -> Value {
    json!({"v":1,"run":"run-1","baseline":"blue","candidate":"green","rules":{
 "floor":72,"max_age_s":120,"http_5xx":{"required":"5"},"p95":{"required":{"max_ns":110,"increase_pct":"10"}},"p99":{"advisory":{"max_ns":100}}},
 "routes":[{"route":"GET /pay","expected":100}]})
}
fn evidence() -> Value {
    let side = |ns| json!({"observed":100,"http_5xx":0,"durations_ns":vec![ns;100]});
    json!({"v":1,"run":"run-1","baseline":"blue","candidate":"green","end":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),"routes":[{"route":"GET /pay","baseline":side(100),"candidate":side(110)}]})
}
fn cli(input: &str, e: Option<&Value>, code: i32) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_revgate"));
    cmd.arg("policy");
    if e.is_some() {
        cmd.arg("--evaluate");
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = child.stdin.take().unwrap();
    writeln!(pipe, "{input}").unwrap();
    if let Some(e) = e {
        writeln!(pipe, "{e}").unwrap();
    }
    drop(pipe);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(code), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stderr).contains("secret"));
    assert!(!String::from_utf8_lossy(&out.stdout).contains("secret"));
    serde_json::from_slice(&out.stdout).unwrap()
}
#[test]
fn validation_has_no_promotion_status_and_rejects_ambiguous_rules() {
    let p = plan();
    let a = cli(&p.to_string(), None, 0);
    assert_eq!(a["status"], "valid");
    assert_eq!(a["fingerprint"].as_str().unwrap().len(), 64);
    assert_eq!(cli(&serde_json::to_string_pretty(&p).unwrap(), None, 0), a);
    for bad in [
        p.to_string().replace("\"v\":1", "\"v\":1,\"v\":1"),
        p.to_string()
            .replace("\"floor\":72", "\"floor\":72,\"floor\":73"),
        p.to_string().replace("required", "advisory"),
        p.to_string()
            .replace("\"v\":1", "\"token\":\"secret\",\"v\":1"),
    ] {
        assert_eq!(cli(&bad, None, 2)["status"], "invalid_policy");
    }
}
#[test]
fn only_complete_fresh_matching_evidence_can_pass() {
    let p = plan().to_string();
    let mut e = evidence();
    let pass = cli(&p, Some(&e), 0);
    assert_eq!(pass["status"], "pass");
    assert_eq!(pass["routes"][0]["p99"], "inconclusive");
    for (path, v) in [
        ("/end", json!(1)),
        ("/candidate", json!("blue")),
        ("/run", json!("different")),
        ("/routes/0/candidate/observed", json!(99)),
        ("/routes/0/baseline/durations_ns", json!([])),
        ("/routes", json!([])),
    ] {
        let mut wrong = e.clone();
        *wrong.pointer_mut(path).unwrap() = v;
        assert_eq!(cli(&p, Some(&wrong), 3)["status"], "inconclusive");
    }
    e["routes"][0]["candidate"]["durations_ns"] = json!(vec![111; 100]);
    assert_eq!(cli(&p, Some(&e), 1)["status"], "regression");
}

#[test]
fn independent_limits_do_not_invent_an_implicit_relative_limit() {
    let mut p = plan();
    let e = evidence();
    p["rules"]["p95"] = json!({"required":{"max_ns":110}});
    let eval = |p: &Value| {
        revgate::policy::run(
            &p.to_string(),
            false,
            Some(&e.to_string()),
            e["end"].as_u64().unwrap(),
        )
    };
    assert_eq!(eval(&p).1, 0);
    p["rules"]["p95"] = json!({"required":{"max_ns":109}});
    assert_eq!(eval(&p).1, 1);
    p["rules"]["p95"] = json!({"required":{"increase_pct":"9"}});
    assert_eq!(eval(&p).1, 1);
    p["rules"]["p95"] = json!("disabled");
    p["rules"]["p99"] = json!({"required":{"max_ns":150}});
    assert_eq!(eval(&p).1, 3);
    p["routes"][0]["rules"] = json!({"floor":100,"max_age_s":1,"http_5xx":{"required":"0"},"p95":"disabled","p99":"disabled"});
    assert_eq!(eval(&p).1, 0);
    p["routes"][0]["expected"] = json!(99);
    assert_eq!(eval(&p).1, 2);
}
#[test]
fn policy_schema_and_raw_input_reject_empty_checks() {
    let schema: Value = serde_json::from_str(include_str!("../schema/policy.v1.json")).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let mut p = plan();
    assert!(validator.is_valid(&p));
    p["rules"]["http_5xx"] = json!("disabled");
    p["rules"]["p95"] = json!("disabled");
    assert!(!validator.is_valid(&p));
    assert_eq!(revgate::policy::run(&p.to_string(), false, None, 0).1, 2);
}
#[cfg(feature = "policy-yaml")]
#[test]
fn yaml_and_json_have_the_same_resolved_fingerprint() {
    let p = plan();
    let yaml = format!(
        "v: 1\nrun: run-1\nbaseline: blue\ncandidate: green\nrules: {}\nroutes: {}\n",
        p["rules"], p["routes"]
    );
    let valid = revgate::policy::run(&yaml, true, None, 0);
    assert_eq!(valid.1, 0);
    assert_eq!(valid, revgate::policy::run(&p.to_string(), false, None, 0));
    assert_eq!(
        revgate::policy::run(&format!("{yaml}\nv: 1"), true, None, 0).1,
        2
    );
}
#[cfg(feature = "mcp")]
#[test]
fn mcp_and_action_evaluate_the_same_inputs_as_cli() {
    let p = plan().to_string();
    let e = evidence();
    let expected = cli(&p, Some(&e), 0);
    let request = json!({"id":1,"jsonrpc":"2.0","method":"tools/call","params":{"name":"policy","_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}},"arguments":{"policy":p,"evidence":e.to_string()}}});
    let mut mcp = Command::new(env!("CARGO_BIN_EXE_revgate"))
        .args(["mcp", "--policy-tool"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(mcp.stdin.take().unwrap(), "{request}").unwrap();
    let out = mcp.wait_with_output().unwrap();
    assert!(out.status.success());
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["result"]["structuredContent"], expected);
    let action = Command::new("sh")
        .arg("action/policy/run.sh")
        .env("BINARY", env!("CARGO_BIN_EXE_revgate"))
        .env("POLICY", &p)
        .env("EVIDENCE", e.to_string())
        .output()
        .unwrap();
    assert!(action.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&action.stdout).unwrap(),
        expected
    );
}

#[test]
fn invalid_overrides_cannot_relax_rules() {
    let run = |p: &Value| revgate::policy::run(&p.to_string(), false, None, 0).1;
    for (key, val) in [
        ("/v", json!(2)),
        ("/candidate", json!("blue")),
        ("/rules/p95", json!({"required":{}})),
        ("/rules/p99", json!({"advisory":{"increase_pct":"-3"}})),
        ("/rules/http_5xx", json!({"required":"NaN"})),
        ("/routes/0/route", json!("${run}")),
        ("/routes/0/route", json!("$(cat)")),
        ("/routes", json!([])),
    ] {
        let mut p = plan();
        *p.pointer_mut(key).unwrap() = val;
        assert_eq!(run(&p), 2, "{p}");
    }
    let mut p = plan();
    p["routes"][0]["rules"] =
        json!({"floor":1,"max_age_s":1,"http_5xx":"disabled","p95":"disabled","p99":"disabled"});
    assert_eq!(run(&p), 2);
    let mut p = plan();
    p["routes"] = json!([p["routes"][0], p["routes"][0]]);
    assert_eq!(run(&p), 2);
    for q in ["p95", "p99", "http_5xx"] {
        let mut p = plan();
        for name in ["p95", "p99", "http_5xx"] {
            p["rules"][name] = if name != q {
                json!("disabled")
            } else if name == "http_5xx" {
                json!({"required":"1"})
            } else {
                json!({"required":{"max_ns":1}})
            };
        }
        assert_eq!(run(&p), 0);
    }
}
#[test]
fn evidence_identity_counts_and_age_are_checked_even_for_rate_only() {
    let mut p = plan();
    p["rules"]["p95"] = json!("disabled");
    p["rules"]["p99"] = json!("disabled");
    let mut e = evidence();
    e["end"] = json!(1000);
    let code =
        |e: &Value, n| revgate::policy::run(&p.to_string(), false, Some(&e.to_string()), n).1;
    for (n, c) in [(999, 3), (1000, 0), (1120, 0), (1121, 3)] {
        assert_eq!(code(&e, n), c)
    }
    for (key, v) in [
        ("/v", json!(2)),
        ("/baseline", json!("other")),
        ("/routes/0/route", json!("GET /other")),
        ("/routes/0/baseline/observed", json!(101)),
        ("/routes/0/baseline/http_5xx", json!(1)),
        ("/routes/0/baseline/http_5xx", json!(101)),
    ] {
        let mut wrong = e.clone();
        *wrong.pointer_mut(key).unwrap() = v;
        assert_eq!(code(&wrong, 1000), 3, "{key}");
    }
    e["routes"][0]["candidate"]["http_5xx"] = json!(6);
    e["routes"][0]["candidate"]["durations_ns"] = json!([]);
    assert_eq!(code(&e, 1000), 1);
}
#[test]
fn exact_byte_caps_are_inclusive() {
    let mut p = plan().to_string();
    p.push_str(&" ".repeat(65536 - p.len()));
    let mut e = evidence();
    e["end"] = json!(10);
    let mut data = e.to_string();
    data.push_str(&" ".repeat(524288 - data.len()));
    let check = |p: &str, e: &str| revgate::policy::run(p, false, Some(e), 10).1;
    assert_eq!(check(&p, &data), 0);
    assert_eq!(check(&p, &format!("{data} ")), 3);
    assert_eq!(check(&format!("{p} "), &data), 2);
}

#[test]
fn multiple_routes_are_order_independent_and_each_must_pass() {
    let mut p = plan();
    let mut e = evidence();
    e["end"] = json!(10);
    let mut second = p["routes"][0].clone();
    second["route"] = json!("GET /refund");
    second["rules"] = json!({"floor":1,"max_age_s":11,"http_5xx":{"required":"0"},"p95":"disabled","p99":"disabled"});
    p["routes"].as_array_mut().unwrap().push(second);
    let mut second = e["routes"][0].clone();
    second["route"] = json!("GET /refund");
    e["routes"].as_array_mut().unwrap().insert(0, second);
    let run = |p: &Value, e: &Value| {
        revgate::policy::run(&p.to_string(), false, Some(&e.to_string()), 21)
    };
    let pass = run(&p, &e);
    assert_eq!(pass.1, 0);
    p["routes"].as_array_mut().unwrap().reverse();
    assert_eq!(run(&p, &e), pass);
    e["routes"][0]["candidate"]["http_5xx"] = json!(1);
    e["routes"][0]["candidate"]["durations_ns"] = json!([]);
    let fail = run(&p, &e);
    assert_eq!(fail.1, 1);
    assert_eq!(fail.0["routes"][1]["http_5xx"], "regression");
    e["routes"][0]["route"] = json!("GET /pay");
    assert_eq!(run(&p, &e).1, 3);
}
#[test]
fn duplicate_keys_and_conflicting_modes_are_never_ignored() {
    let p = plan().to_string();
    for raw in [
        p.replace("\"max_ns\":110", "\"max_ns\":110,\"max_ns\":111"),
        p.replace(
            "\"required\":\"5\"",
            "\"required\":\"5\",\"advisory\":\"1\"",
        ),
        p.replace(
            "\"required\":\"5\"",
            "\"required\":\"5\",\"required\":\"2\"",
        ),
    ] {
        assert_eq!(revgate::policy::run(&raw, false, None, 0).1, 2, "{raw}");
    }
    let raw = evidence()
        .to_string()
        .replace("\"observed\":100", "\"observed\":99,\"observed\":100");
    assert_eq!(
        revgate::policy::run(&p, false, Some(&raw), evidence()["end"].as_u64().unwrap()).1,
        3
    );
}

#[test]
fn invalid_policy_returns_before_any_evidence_is_available() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_revgate"))
        .args(["policy", "--evaluate"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = child.stdin.take().unwrap();
    writeln!(pipe, "{{}}").unwrap();
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(3) && child.try_wait().unwrap().is_none()
    {
        std::thread::sleep(std::time::Duration::from_millis(10))
    }
    let status = child.try_wait().unwrap();
    drop(pipe);
    child.wait().unwrap();
    assert_eq!(status.and_then(|s| s.code()), Some(2));
}

#[cfg(feature = "policy-yaml")]
#[test]
fn cli_stops_at_the_yaml_document_separator() {
    let p = plan();
    let yaml = format!(
        "v: 1\nrun: run-1\nbaseline: blue\ncandidate: green\nrules: {}\nroutes: {}\n",
        p["rules"], p["routes"]
    );
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_revgate"))
        .args(["policy", "--yaml", "--evaluate"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(cmd.stdin.take().unwrap(), "{yaml}---\n{}", evidence()).unwrap();
    let out = cmd.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["status"], "pass");
}
