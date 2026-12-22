#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use std::process::Output;

use common::{FakeImbh, clickhouse_body, with_output};
use serde_json::{Value, json};

const BASELINE: &str = "64b8d95f77";
const CANDIDATE: &str = "75bc9649b6";

fn row(route: &str, revision: &str, index: usize, http_status: u16) -> Value {
    let prefix = match (route, revision == BASELINE) {
        ("GET /checkout", true) => 0xb,
        ("GET /checkout", false) => 0xc,
        (_, true) => 0xd,
        (_, false) => 0xe,
    };
    json!({
        "trace_id": format!("{prefix:x}{index:031x}"),
        "span_id": format!("{index:016x}"),
        "route": route,
        "revision": revision,
        "http_status": http_status,
    })
}

fn spans(route: &str, revision: &str, count: usize, failing: usize) -> Vec<Value> {
    (0..count)
        .map(|i| row(route, revision, i, if i < failing { 503 } else { 200 }))
        .collect()
}

fn several() -> Vec<Value> {
    let mut rows = spans("GET /checkout", BASELINE, 100, 1);
    rows.extend(spans("GET /checkout", CANDIDATE, 100, 2));
    rows.extend(spans("POST /cart", BASELINE, 120, 0));
    rows.extend(spans("POST /cart", CANDIDATE, 120, 12));
    rows
}

fn args(routes: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = [
        "compare",
        "--namespace",
        "demo",
        "--deployment",
        "checkout",
        "--run-id",
        "smoke-42",
        "--baseline",
        BASELINE,
        "--candidate",
        CANDIDATE,
        "--expected-per-revision",
        "100",
        "--max-delta-pp",
        "5",
        "--timeout",
        "10s",
        "--poll-interval",
        "50ms",
    ]
    .map(String::from)
    .to_vec();
    for route in routes {
        args.extend(["--route".to_owned(), (*route).to_owned()]);
    }
    args
}

fn run_golden(args: &[String]) -> Output {
    let Some(binary) = std::env::var_os("REVGATE_GOLDEN_BINARY") else {
        return common::run_with_env(args, &[]);
    };
    common::with_env(std::process::Command::new(binary).args(args), &[])
        .output()
        .unwrap()
}

fn stdout(output: &Output, url: &str) -> String {
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .replace(url, "STORE")
}

fn imbh(rows: Vec<Value>, routes: &[&str]) -> (Option<i32>, String, String, String) {
    let imbh = FakeImbh::serving(rows);
    let mut args = args(routes);
    args.extend(["--imbh-url".to_owned(), imbh.url.clone()]);
    let json = run_golden(&with_output(&args, "json"));
    let text = run_golden(&with_output(&args, "text"));
    assert_eq!(json.status.code(), text.status.code());
    (
        json.status.code(),
        stdout(&json, &imbh.url),
        stdout(&text, &imbh.url),
        imbh.first_sql(),
    )
}

fn clickhouse(
    rows: Vec<Value>,
    routes: &[&str],
) -> (Option<i32>, String, String, Vec<(String, String)>) {
    let rows: Vec<Value> = rows
        .into_iter()
        .map(|mut row| {
            row["http_status"] = Value::from(row["http_status"].to_string());
            row
        })
        .collect();
    let body = clickhouse_body(rows);
    let clickhouse = FakeImbh::start(move |_| (200, body.clone()));
    let mut args = args(routes);
    args.extend(["--store", "clickhouse", "--clickhouse-url", &clickhouse.url].map(String::from));
    let output = run_golden(&with_output(&args, "json"));
    let query = &clickhouse.clickhouse_queries()[0];
    (
        output.status.code(),
        stdout(&output, &clickhouse.url),
        query.sql.clone(),
        query.params(),
    )
}

fn pairs(pairs: Vec<(&str, &str)>) -> Vec<(String, String)> {
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

const IMBH_SQL: &str = "SELECT hex(trace_id) AS trace_id, hex(span_id) AS span_id, name AS route, json_get_str(resource, 'k8s.pod.label.pod-template-hash') AS revision, json_get_num(attributes, 'http.response.status_code') AS http_status FROM spans WHERE kind = 'SERVER' AND name IN (ROUTES) AND json_get_str(resource, 'k8s.namespace.name') = 'demo' AND json_get_str(resource, 'k8s.deployment.name') = 'checkout' AND json_get_str(attributes, 'revgate.run_id') = 'smoke-42' AND json_get_str(resource, 'k8s.pod.label.pod-template-hash') IN ('64b8d95f77', '75bc9649b6')";

const CLICKHOUSE_SQL: &str = "SELECT TraceId AS trace_id, SpanId AS span_id, SpanName AS route, ResourceAttributes[{revision_attribute:String}] AS revision, SpanAttributes[{status_attribute:String}] AS http_status FROM {database:Identifier}.{table:Identifier} WHERE SpanKind = 'Server' AND SpanName IN {routes:Array(String)} AND ResourceAttributes['k8s.namespace.name'] = {namespace:String} AND ResourceAttributes['k8s.deployment.name'] = {deployment:String} AND SpanAttributes[{run_id_attribute:String}] = {run_id:String} AND ResourceAttributes[{revision_attribute:String}] IN ({baseline:String}, {candidate:String}) FORMAT JSON";

#[test]
fn one_imbh_route_without_a_latency_limit_keeps_its_sql_json_text_and_exit_code() {
    let mut rows = spans("GET /checkout", BASELINE, 100, 2);
    rows.extend(spans("GET /checkout", CANDIDATE, 100, 10));
    let (code, json, text, sql) = imbh(rows, &["GET /checkout"]);
    assert_eq!(code, Some(1));
    assert_eq!(sql, IMBH_SQL.replace("ROUTES", "'GET /checkout'"));
    assert_eq!(
        json,
        r#"{"schema_version":1,"status":"regression","expected_per_revision":100,"baseline":{"revision":"64b8d95f77","observed":100,"http_5xx":2},"candidate":{"revision":"75bc9649b6","observed":100,"http_5xx":10},"delta_pp":8.0,"max_delta_pp":5.0,"resolution_pp":1.0,"interval_pp":{"low":0.988362952597098,"high":14.697911557206822},"warnings":["allowance_within_chance"],"evidence":[{"trace_id":"c0000000000000000000000000000000","http_status":503},{"trace_id":"c0000000000000000000000000000001","http_status":503},{"trace_id":"c0000000000000000000000000000002","http_status":503}]}
"#
    );
    assert_eq!(
        text,
        r#"REGRESSION  the 5xx rate of the candidate rose by more than the allowance

  revision    requests  5xx    rate
  64b8d95f77       100    2   2.00%  baseline
  75bc9649b6       100   10  10.00%  candidate

  difference  +8 pp
  allowed     5 pp
  resolution  1 pp per failed request
  interval    +0.99 to +14.7 pp (95%)
  expected    100 spans per revision

  warning  the allowance is inside the interval: chance alone can decide the verdict at these counts

  evidence
    c0000000000000000000000000000000  HTTP 503
    c0000000000000000000000000000001  HTTP 503
    c0000000000000000000000000000002  HTTP 503

next
  revgate trace c0000000000000000000000000000000 --imbh-url STORE
"#
    );
}

#[test]
fn several_imbh_routes_without_a_latency_limit_keep_their_sql_json_text_and_exit_code() {
    let (code, json, text, sql) = imbh(several(), &["GET /checkout", "POST /cart", "GET /health"]);
    assert_eq!(code, Some(1));
    assert_eq!(
        sql,
        IMBH_SQL.replace("ROUTES", "'GET /checkout', 'POST /cart', 'GET /health'")
    );
    assert_eq!(
        json,
        r#"{"schema_version":1,"status":"regression","expected_per_revision":100,"max_delta_pp":5.0,"routes":[{"route":"GET /checkout","status":"pass","baseline":{"revision":"64b8d95f77","observed":100,"http_5xx":1},"candidate":{"revision":"75bc9649b6","observed":100,"http_5xx":2},"delta_pp":1.0,"resolution_pp":1.0,"interval_pp":{"low":-3.2612498173693742,"high":5.222034131094865},"warnings":["allowance_within_chance"],"evidence":[{"trace_id":"c0000000000000000000000000000000","http_status":503},{"trace_id":"c0000000000000000000000000000001","http_status":503}]},{"route":"POST /cart","status":"regression","baseline":{"revision":"64b8d95f77","observed":120,"http_5xx":0},"candidate":{"revision":"75bc9649b6","observed":120,"http_5xx":12},"delta_pp":10.0,"resolution_pp":0.8333333333333334,"interval_pp":{"low":4.131868873349628,"high":15.540262274191354},"warnings":["allowance_within_chance"],"evidence":[{"trace_id":"e0000000000000000000000000000000","http_status":503},{"trace_id":"e0000000000000000000000000000001","http_status":503},{"trace_id":"e0000000000000000000000000000002","http_status":503}]},{"route":"GET /health","status":"inconclusive","reason":"insufficient_spans","baseline":{"revision":"64b8d95f77","observed":0,"http_5xx":0},"candidate":{"revision":"75bc9649b6","observed":0,"http_5xx":0},"evidence":[]}]}
"#
    );
    assert_eq!(
        text,
        r#"REGRESSION  the 5xx rate of the candidate rose by more than the allowance on 1 of 3 routes

  status        difference  route
  REGRESSION    +10 pp      POST /cart
  INCONCLUSIVE  -           GET /health
  PASS          +1 pp       GET /checkout

route  POST /cart
  REGRESSION  the 5xx rate of the candidate rose by more than the allowance

    revision    requests  5xx    rate
    64b8d95f77       120    0   0.00%  baseline
    75bc9649b6       120   12  10.00%  candidate

    difference  +10 pp
    allowed     5 pp
    resolution  0.83 pp per failed request
    interval    +4.13 to +15.54 pp (95%)
    expected    100 spans per revision

    warning  the allowance is inside the interval: chance alone can decide the verdict at these counts

    evidence
      e0000000000000000000000000000000  HTTP 503
      e0000000000000000000000000000001  HTTP 503
      e0000000000000000000000000000002  HTTP 503

route  GET /health
  INCONCLUSIVE  fewer spans than expected: the baseline has 0 and the candidate has 0 of 100

    revision    requests  5xx  rate
    64b8d95f77         0    0     -  baseline
    75bc9649b6         0    0     -  candidate

    allowed   5 pp
    expected  100 spans per revision

route  GET /checkout
  PASS  the 5xx rate of the candidate rose within the allowance

    revision    requests  5xx   rate
    64b8d95f77       100    1  1.00%  baseline
    75bc9649b6       100    2  2.00%  candidate

    difference  +1 pp
    allowed     5 pp
    resolution  1 pp per failed request
    interval    -3.26 to +5.22 pp (95%)
    expected    100 spans per revision

    warning  the allowance is inside the interval: chance alone can decide the verdict at these counts

    evidence
      c0000000000000000000000000000000  HTTP 503
      c0000000000000000000000000000001  HTTP 503

next
  revgate doctor --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /health' --imbh-url STORE
  revgate trace e0000000000000000000000000000000 --imbh-url STORE
"#
    );
}

#[test]
fn one_clickhouse_route_without_a_latency_limit_keeps_its_sql_parameters_json_and_exit_code() {
    let mut rows = spans("GET /checkout", BASELINE, 100, 0);
    rows.extend(spans("GET /checkout", CANDIDATE, 100, 3));
    let (code, json, sql, params) = clickhouse(rows, &["GET /checkout"]);
    assert_eq!(code, Some(0));
    assert_eq!(sql, CLICKHOUSE_SQL);
    assert_eq!(
        params,
        pairs(vec![
            ("database", "otel"),
            ("table", "otel_traces"),
            ("revision_attribute", "k8s.pod.label.pod-template-hash"),
            ("run_id_attribute", "revgate.run_id"),
            ("status_attribute", "http.response.status_code"),
            ("namespace", "demo"),
            ("deployment", "checkout"),
            ("run_id", "smoke-42"),
            ("baseline", "64b8d95f77"),
            ("candidate", "75bc9649b6"),
            ("routes", "['GET /checkout']"),
        ])
    );
    assert_eq!(
        json,
        r#"{"schema_version":1,"status":"pass","expected_per_revision":100,"baseline":{"revision":"64b8d95f77","observed":100,"http_5xx":0},"candidate":{"revision":"75bc9649b6","observed":100,"http_5xx":3},"delta_pp":3.0,"max_delta_pp":5.0,"resolution_pp":1.0,"interval_pp":{"low":-1.2833620389240075,"high":7.165714980100478},"warnings":["allowance_within_chance"],"evidence":[{"trace_id":"c0000000000000000000000000000000","http_status":503},{"trace_id":"c0000000000000000000000000000001","http_status":503},{"trace_id":"c0000000000000000000000000000002","http_status":503}]}
"#
    );
}

#[test]
fn several_clickhouse_routes_without_a_latency_limit_keep_their_sql_parameters_json_and_exit_code()
{
    let (code, json, sql, params) = clickhouse(several(), &["GET /checkout", "POST /cart"]);
    assert_eq!(code, Some(1));
    assert_eq!(sql, CLICKHOUSE_SQL);
    assert_eq!(
        params,
        pairs(vec![
            ("database", "otel"),
            ("table", "otel_traces"),
            ("revision_attribute", "k8s.pod.label.pod-template-hash"),
            ("run_id_attribute", "revgate.run_id"),
            ("status_attribute", "http.response.status_code"),
            ("namespace", "demo"),
            ("deployment", "checkout"),
            ("run_id", "smoke-42"),
            ("baseline", "64b8d95f77"),
            ("candidate", "75bc9649b6"),
            ("routes", "['GET /checkout','POST /cart']"),
        ])
    );
    assert_eq!(
        json,
        r#"{"schema_version":1,"status":"regression","expected_per_revision":100,"max_delta_pp":5.0,"routes":[{"route":"GET /checkout","status":"pass","baseline":{"revision":"64b8d95f77","observed":100,"http_5xx":1},"candidate":{"revision":"75bc9649b6","observed":100,"http_5xx":2},"delta_pp":1.0,"resolution_pp":1.0,"interval_pp":{"low":-3.2612498173693742,"high":5.222034131094865},"warnings":["allowance_within_chance"],"evidence":[{"trace_id":"c0000000000000000000000000000000","http_status":503},{"trace_id":"c0000000000000000000000000000001","http_status":503}]},{"route":"POST /cart","status":"regression","baseline":{"revision":"64b8d95f77","observed":120,"http_5xx":0},"candidate":{"revision":"75bc9649b6","observed":120,"http_5xx":12},"delta_pp":10.0,"resolution_pp":0.8333333333333334,"interval_pp":{"low":4.131868873349628,"high":15.540262274191354},"warnings":["allowance_within_chance"],"evidence":[{"trace_id":"e0000000000000000000000000000000","http_status":503},{"trace_id":"e0000000000000000000000000000001","http_status":503},{"trace_id":"e0000000000000000000000000000002","http_status":503}]}]}
"#
    );
}
