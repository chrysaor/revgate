#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Output;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use common::run_with_env;
use revgate::report::{SEND_SCHEMA, Status};
use serde_json::{Value, json};

const BASELINE: &str = "aaaaaaaaaa";
const CANDIDATE: &str = "bbbbbbbbbb";
const SECRET: &str = "s3cret-token-value";

#[derive(Debug, Clone)]
struct AppRequest {
    line: String,
    headers: Vec<(String, String)>,
    connection: usize,
    arrived: Instant,
}

impl AppRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn trace_id(&self) -> String {
        let traceparent = self.header("traceparent").unwrap();
        let parts: Vec<&str> = traceparent.split('-').collect();
        assert_eq!(parts.len(), 4, "{traceparent}");
        assert_eq!(parts[0], "00", "{traceparent}");
        assert_eq!(parts[3], "01", "{traceparent}");
        for (part, len) in [(parts[1], 32), (parts[2], 16)] {
            assert_eq!(part.len(), len, "{traceparent}");
            assert!(
                part.chars()
                    .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
                "{traceparent}"
            );
            assert!(part.chars().any(|c| c != '0'), "{traceparent}");
        }
        parts[1].to_owned()
    }
}

struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    delay: Duration,
}

impl Reply {
    fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            delay: Duration::ZERO,
        }
    }

    fn revision(mut self, revision: &str) -> Self {
        self.headers
            .push(("x-revgate-revision", revision.to_owned()));
        self
    }
}

struct FakeApp {
    url: String,
    requests: Arc<Mutex<Vec<AppRequest>>>,
    connections: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

impl FakeApp {
    fn start(respond: impl Fn(usize) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Self {
            url,
            requests: Arc::new(Mutex::new(Vec::new())),
            connections: Arc::new(AtomicUsize::new(0)),
            peak: Arc::new(AtomicUsize::new(0)),
        };
        let requests = Arc::clone(&app.requests);
        let connections = Arc::clone(&app.connections);
        let peak = Arc::clone(&app.peak);
        let respond = Arc::new(respond);
        let in_flight = Arc::new(AtomicUsize::new(0));
        thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.unwrap();
                let connection = connections.fetch_add(1, Ordering::SeqCst);
                let requests = Arc::clone(&requests);
                let respond = Arc::clone(&respond);
                let in_flight = Arc::clone(&in_flight);
                let peak = Arc::clone(&peak);
                thread::spawn(move || {
                    serve(stream, connection, &requests, &*respond, &in_flight, &peak);
                });
            }
        });
        app
    }

    fn requests(&self) -> Vec<AppRequest> {
        self.requests.lock().unwrap().clone()
    }
}

fn serve(
    stream: TcpStream,
    connection: usize,
    requests: &Mutex<Vec<AppRequest>>,
    respond: &(impl Fn(usize) -> Reply + ?Sized),
    in_flight: &AtomicUsize,
    peak: &AtomicUsize,
) {
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let arrived = Instant::now();
        let mut headers = Vec::new();
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).unwrap_or(0) == 0 {
                return;
            }
            let header = header.trim_end();
            if header.is_empty() {
                break;
            }
            let (name, value) = header.split_once(':').unwrap();
            headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
        }
        let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        peak.fetch_max(now, Ordering::SeqCst);
        let index = {
            let mut all = requests.lock().unwrap();
            all.push(AppRequest {
                line: line.trim_end().to_owned(),
                headers,
                connection,
                arrived,
            });
            all.len() - 1
        };
        let reply = respond(index);
        thread::sleep(reply.delay);
        let mut head = format!("HTTP/1.1 {} Fake\r\nContent-Length: 2\r\n", reply.status);
        for (name, value) in &reply.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        in_flight.fetch_sub(1, Ordering::SeqCst);
        if writer.write_all(head.as_bytes()).is_err() || writer.write_all(b"ok").is_err() {
            return;
        }
        let _ = writer.flush();
    }
}

fn args(url: &str, count: u64) -> Vec<String> {
    [
        "send",
        "--url",
        url,
        "--run-id",
        "run-42",
        "--count",
        &count.to_string(),
        "--timeout",
        "20s",
    ]
    .map(String::from)
    .to_vec()
}

fn timeout(mut args: Vec<String>, timeout: &str) -> Vec<String> {
    args[8] = timeout.to_owned();
    args
}

fn with(mut args: Vec<String>, extra: &[&str]) -> Vec<String> {
    args.extend(extra.iter().map(|s| (*s).to_owned()));
    args
}

fn run(args: &[String]) -> Output {
    run_with_env(args, &[])
}

fn schema() -> Value {
    serde_json::from_str(SEND_SCHEMA).unwrap()
}

fn json_stdout(output: &Output) -> Value {
    common::json_stdout(output, &schema())
}

fn unreachable_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

fn split_by_index(index: usize) -> Reply {
    if index.is_multiple_of(2) {
        Reply::status(200).revision(BASELINE)
    } else if index % 4 == 1 {
        Reply::status(503).revision(CANDIDATE)
    } else {
        Reply::status(200).revision(CANDIDATE)
    }
}

#[test]
fn the_tally_of_each_revision_matches_what_the_app_answered_with_exit_0() {
    let app = FakeApp::start(split_by_index);

    let output = run(&args(&format!("{}/checkout?i=7", app.url), 20));

    assert_eq!(output.status.code(), Some(0));
    let requests = app.requests();
    assert_eq!(requests.len(), 20);
    let mut failed: Vec<String> = requests
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 4 == 1)
        .map(|(_, r)| r.trace_id())
        .collect();
    failed.sort();
    let evidence: Vec<Value> = failed[..3]
        .iter()
        .map(|t| json!({"trace_id": t, "http_status": 503}))
        .collect();
    assert_eq!(
        json_stdout(&output),
        json!({
            "schema_version": 1,
            "status": "ok",
            "run_id": "run-42",
            "requested": 20,
            "sent": 20,
            "answered": 20,
            "truncated": false,
            "revisions": [
                {"revision": BASELINE, "answered": 10, "statuses": {"200": 10}, "evidence": []},
                {
                    "revision": CANDIDATE,
                    "answered": 10,
                    "statuses": {"200": 5, "503": 5},
                    "evidence": evidence,
                },
            ],
        })
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("20 of 20"), "{stderr}");
}

#[test]
fn every_request_carries_the_run_id_and_a_traceparent_of_its_own() {
    let app = FakeApp::start(split_by_index);

    let output = run(&args(&format!("{}/checkout?i=7", app.url), 12));

    assert_eq!(output.status.code(), Some(0));
    let requests = app.requests();
    assert_eq!(requests.len(), 12);
    for request in &requests {
        assert_eq!(request.line, "GET /checkout?i=7 HTTP/1.1");
        assert_eq!(request.header("x-revgate-run-id"), Some("run-42"));
        assert_eq!(request.header("content-length"), None);
        assert_eq!(request.header("transfer-encoding"), None);
    }
    let traces: BTreeSet<String> = requests.iter().map(AppRequest::trace_id).collect();
    assert_eq!(traces.len(), 12);
    assert!(
        traces.iter().any(|t| !t.starts_with("0000000000000000")),
        "{traces:?}"
    );
    assert!(
        traces.iter().any(|t| !t.ends_with("0000000000000000")),
        "{traces:?}"
    );
}

#[test]
fn the_method_and_the_headers_reach_the_app_and_no_header_value_is_printed() {
    let app = FakeApp::start(|_| Reply::status(201));
    let authorization = format!("authorization=Bearer {SECRET}");

    let output = run(&with(
        args(&format!("{}/orders", app.url), 2),
        &[
            "--method",
            "post",
            "--header",
            &authorization,
            "--header",
            "X-Tenant=blue=green",
            "--header",
            "x-empty=",
        ],
    ));

    assert_eq!(output.status.code(), Some(0));
    let requests = app.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.line, "POST /orders HTTP/1.1");
        assert_eq!(request.header("content-length"), Some("0"));
        assert_eq!(request.header("transfer-encoding"), None);
        let bearer = format!("Bearer {SECRET}");
        assert_eq!(request.header("authorization"), Some(bearer.as_str()));
        assert_eq!(request.header("x-tenant"), Some("blue=green"));
        assert_eq!(request.header("x-empty"), Some(""));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    for text in [&stdout, &stderr] {
        assert!(!text.contains(SECRET), "{text}");
        assert!(!text.contains(&app.url), "{text}");
    }
    assert_eq!(
        json_stdout(&output)["revisions"],
        json!([{"revision": null, "answered": 2, "statuses": {"201": 2}, "evidence": []}])
    );
}

#[test]
fn a_response_without_a_valid_revision_header_counts_under_null() {
    let app = FakeApp::start(|index| match index {
        0 => Reply::status(500).revision("not a revision!"),
        1 => Reply::status(200),
        2 => Reply::status(200).revision(&"c".repeat(64)),
        _ => Reply::status(200).revision(CANDIDATE),
    });

    let output = run(&args(&app.url, 4));

    assert_eq!(output.status.code(), Some(0));
    let trace = app.requests()[0].trace_id();
    assert_eq!(
        json_stdout(&output)["revisions"],
        json!([
            {"revision": CANDIDATE, "answered": 1, "statuses": {"200": 1}, "evidence": []},
            {
                "revision": null,
                "answered": 3,
                "statuses": {"200": 2, "500": 1},
                "evidence": [{"trace_id": trace, "http_status": 500}],
            },
        ])
    );
}

#[test]
fn every_request_opens_a_connection_of_its_own() {
    let app = FakeApp::start(|_| Reply::status(200).revision(BASELINE));

    let output = run(&with(args(&app.url, 6), &["--concurrency", "2"]));

    assert_eq!(output.status.code(), Some(0));
    let connections: BTreeSet<usize> = app.requests().iter().map(|r| r.connection).collect();
    assert_eq!(connections.len(), 6);
    assert_eq!(app.connections.load(Ordering::SeqCst), 6);
}

#[test]
fn a_redirect_is_counted_and_not_followed() {
    let target = FakeApp::start(|_| Reply::status(200).revision(BASELINE));
    let location = format!("{}/elsewhere", target.url);
    let app = FakeApp::start(move |_| {
        let mut reply = Reply::status(302).revision(CANDIDATE);
        reply.headers.push(("location", location.clone()));
        reply
    });

    let output = run(&args(&app.url, 3));

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(app.requests().len(), 3);
    assert_eq!(target.requests().len(), 0);
    assert_eq!(
        json_stdout(&output)["revisions"],
        json!([{"revision": CANDIDATE, "answered": 3, "statuses": {"302": 3}, "evidence": []}])
    );
}

#[test]
fn concurrency_is_the_number_of_requests_in_flight_at_once() {
    for (concurrency, count) in [(1, 3), (4, 12)] {
        let app = FakeApp::start(|_| Reply {
            delay: Duration::from_millis(400),
            ..Reply::status(200)
        });

        let output = run(&with(
            args(&app.url, count),
            &["--concurrency", &concurrency.to_string()],
        ));

        assert_eq!(output.status.code(), Some(0), "concurrency {concurrency}");
        assert_eq!(app.requests().len(), count as usize);
        assert_eq!(
            app.peak.load(Ordering::SeqCst),
            concurrency,
            "concurrency {concurrency}"
        );
    }
}

#[test]
fn an_unreachable_app_is_incomplete_with_exit_8() {
    let url = unreachable_url();

    let output = run(&with(args(&url, 3), &["--concurrency", "3"]));

    assert_eq!(output.status.code(), Some(8));
    let report = json_stdout(&output);
    assert_eq!(report["status"], "incomplete");
    assert_eq!(report["sent"], 3);
    assert_eq!(report["answered"], 0);
    assert_eq!(report["revisions"], json!([]));
    let error = report["error"].as_str().unwrap();
    assert!(!error.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("0 answered"), "{stderr}");
    assert!(!stderr.contains(&url), "{stderr}");
}

#[test]
fn some_unanswered_requests_leave_the_answered_ones_in_the_tally() {
    let app = FakeApp::start(|index| match index {
        1 => Reply::status(600),
        _ => Reply::status(500).revision(CANDIDATE),
    });

    let output = run(&args(&app.url, 3));

    assert_eq!(output.status.code(), Some(8));
    let report = json_stdout(&output);
    assert_eq!(report["status"], "incomplete");
    assert_eq!(report["sent"], 3);
    assert_eq!(report["answered"], 2);
    assert_eq!(report["revisions"][0]["statuses"], json!({"500": 2}));
    let error = report["error"].as_str().unwrap();
    assert!(error.contains("600"), "{error}");
}

#[test]
fn a_slow_app_is_incomplete_with_exit_8_within_the_timeout() {
    let app = FakeApp::start(|_| Reply {
        delay: Duration::from_secs(8),
        ..Reply::status(200)
    });
    let args = timeout(args(&app.url, 3), "3s");

    let output = run(&args);

    assert_eq!(output.status.code(), Some(8));
    let requests = app.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].arrived.elapsed() < Duration::from_secs(3),
        "the command ran past --timeout 3s after its request"
    );
    let report = json_stdout(&output);
    assert_eq!(report["sent"], 1);
    assert_eq!(report["answered"], 0);
    let error = report["error"].as_str().unwrap();
    assert!(error.contains("timeout"), "{error}");
}

#[test]
fn argument_errors_exit_2_with_empty_stdout() {
    let url = "http://127.0.0.1:9";
    let cases = [
        vec!["send".to_owned()],
        args(url, 0),
        args(url, 100_001),
        args("ftp://127.0.0.1:9", 1),
        args("http://", 1),
        args("127.0.0.1:9", 1),
        args("http://127.0.0.1:9/a b", 1),
        with(args(url, 1), &["--concurrency", "0"]),
        with(args(url, 1), &["--concurrency", "65"]),
        with(args(url, 1), &["--method", "TRACE"]),
        with(args(url, 1), &["--header", "authorization"]),
        with(args(url, 1), &["--header", "=value"]),
        with(args(url, 1), &["--header", "bad name=value"]),
        with(args(url, 1), &["--header", "x-a=line\r\nx-b: injected"]),
        with(args(url, 1), &["--header", "x-a=\u{e9}"]),
        with(args(url, 1), &["--header", "X-Revgate-Run-Id=other"]),
        with(args(url, 1), &["--header", "traceparent=00-x"]),
        with(args(url, 1), &["--header", "content-length=10"]),
        with(args(url, 1), &["--header", "transfer-encoding=chunked"]),
        timeout(args(url, 1), "0s"),
        timeout(args(url, 1), "25h"),
        with(args(url, 1), &["--run-id", "run 42"]),
    ];
    for args in cases {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(2), "args: {args:?}");
        assert!(output.stdout.is_empty(), "args: {args:?}");
    }
}

#[test]
fn the_largest_count_and_concurrency_are_accepted() {
    let app = FakeApp::start(|_| Reply {
        delay: Duration::from_secs(8),
        ..Reply::status(200)
    });

    let output = run(&with(
        timeout(args(&app.url, 100_000), "2s"),
        &["--concurrency", "64"],
    ));

    assert_eq!(output.status.code(), Some(8));
    let report = json_stdout(&output);
    assert_eq!(report["requested"], 100_000);
    assert_eq!(report["sent"], 64);
    assert_eq!(app.peak.load(Ordering::SeqCst), 64);
}

#[cfg(not(feature = "tls"))]
#[test]
fn without_tls_an_https_url_is_an_argument_error_with_exit_2() {
    let output = run(&args("https://127.0.0.1:9", 1));

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("no TLS support"), "{stderr}");
}

#[cfg(feature = "tls")]
#[test]
fn with_tls_an_https_url_is_sent_over_tls() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let first_bytes = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(10)))
                        .unwrap();
                    let mut hello = [0u8; 3];
                    std::io::Read::read_exact(&mut stream, &mut hello).unwrap();
                    return Some(hello);
                }
                Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
                Err(_) => return None,
            }
        }
    });

    let output = run(&timeout(args(&url, 1), "5s"));

    assert_eq!(output.status.code(), Some(8));
    assert_eq!(json_stdout(&output)["answered"], 0);
    let hello = first_bytes
        .join()
        .unwrap()
        .expect("revgate opened no connection to the app");
    assert_eq!(hello[0], 0x16, "a TLS handshake record starts with 0x16");
    assert_eq!(hello[1], 0x03);
}

#[test]
fn schema_send_prints_the_schema_with_every_status() {
    let output = run(&["schema".to_owned(), "send".to_owned()]);

    assert_eq!(output.status.code(), Some(0));
    let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(printed, schema());
    let in_schema: BTreeSet<String> = printed["properties"]["status"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    let in_rust: BTreeSet<String> = Status::SEND
        .iter()
        .map(|s| {
            serde_json::to_value(s)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(in_schema, in_rust);
}

#[test]
fn the_schema_is_a_valid_draft_2020_12_schema() {
    jsonschema::meta::validate(&schema()).unwrap();
}

#[test]
fn the_schema_check_rejects_an_output_that_breaks_the_contract() {
    let app = FakeApp::start(|_| Reply::status(500).revision(CANDIDATE));
    let ok = json_stdout(&run(&args(&app.url, 2)));
    let validator = jsonschema::validator_for(&schema()).unwrap();
    assert!(validator.is_valid(&ok));
    let broken: BTreeMap<&str, Value> = BTreeMap::from([
        ("/status", json!("incomplete")),
        ("/run_id", json!("run 42")),
        ("/requested", json!(0)),
        ("/revisions/0/revision", json!("")),
        ("/revisions/0/answered", json!(0)),
        ("/revisions/0/statuses", json!({})),
        ("/revisions/0/evidence/0/http_status", json!(200)),
        ("/revisions/0/evidence/0/trace_id", json!("ABC")),
        ("/revisions/0/url", json!("http://example.test")),
    ]);
    for (pointer, value) in broken {
        let mut output = ok.clone();
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        output.pointer_mut(parent).unwrap()[key] = value;
        assert!(!validator.is_valid(&output), "{pointer}: {output}");
    }
}

mod text {
    use super::*;
    use common::{field, next_commands, row, text_stdout, with_output};

    #[test]
    fn the_counts_and_each_revision_are_the_json_values_and_revisions_comes_next() {
        let app = FakeApp::start(split_by_index);
        let args = args(&format!("{}/checkout", app.url), 20);

        let json = json_stdout(&run(&with_output(&args, "json")));
        let output = run(&with_output(&args, "text"));
        let text = text_stdout(&output);

        assert_eq!(output.status.code(), Some(0));
        assert_eq!(
            text.lines().next().unwrap(),
            format!(
                "OK  {} of {} requests answered",
                json["answered"], json["requested"]
            )
        );
        assert_eq!(field(&text, "run"), json["run_id"].as_str());
        for name in ["requested", "sent", "answered"] {
            assert_eq!(field(&text, name), Some(json[name].to_string().as_str()));
        }
        for revision in json["revisions"].as_array().unwrap() {
            let words = row(&text, revision["revision"].as_str().unwrap());
            assert_eq!(words[1], revision["answered"].to_string());
            let statuses: Vec<String> = revision["statuses"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(status, n)| format!("{status}: {n}"))
                .collect();
            assert_eq!(words[2..].join(" "), statuses.join(", "));
        }
        let shown: Vec<String> = text
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .filter(|words| words.first().is_some_and(|id| id.len() == 32))
            .map(|words| words[1..].join(" "))
            .collect();
        let evidence: Vec<String> = json["revisions"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|revision| {
                revision["evidence"].as_array().unwrap().iter().map(|e| {
                    format!(
                        "HTTP {} {}",
                        e["http_status"],
                        revision["revision"].as_str().unwrap()
                    )
                })
            })
            .collect();
        assert_eq!(shown, evidence, "the trace IDs differ between runs: {text}");
        assert_eq!(
            next_commands(&text),
            [
                "revgate revisions --run-id run-42",
                "add --namespace and --deployment"
            ]
        );
    }

    #[test]
    fn an_unreachable_app_shows_the_error_with_exit_8() {
        let output = run(&with_output(&args(&unreachable_url(), 2), "text"));

        assert_eq!(output.status.code(), Some(8));
        let text = text_stdout(&output);
        assert!(
            text.starts_with("INCOMPLETE  0 of 2 requests answered\n"),
            "{text}"
        );
        assert!(field(&text, "error").unwrap().starts_with("io: "), "{text}");
    }

    #[test]
    fn no_header_value_and_no_url_reach_the_text() {
        let app = FakeApp::start(split_by_index);
        let url = format!("{}/checkout?token={SECRET}", app.url);
        let args = with(
            args(&url, 4),
            &["--header", &format!("authorization=Bearer {SECRET}")],
        );

        let output = run(&with_output(&args, "text"));

        assert_eq!(output.status.code(), Some(0));
        let text = text_stdout(&output);
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(!text.contains(SECRET) && !text.contains(&app.url), "{text}");
        assert!(!stderr.contains(SECRET), "{stderr}");
    }
}
