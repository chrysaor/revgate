#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread;
use std::time::Instant;

use serde_json::Value;

pub struct Recorded {
    pub request_line: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub arrived: Instant,
}

pub struct FakeImbh {
    pub url: String,
    pub requests: Arc<Mutex<Vec<Recorded>>>,
}

impl FakeImbh {
    pub fn start(respond: impl Fn(usize) -> (u16, String) + Send + 'static) -> Self {
        Self::listen("http", Ok, respond)
    }

    pub fn listen<S: Read + Write>(
        scheme: &str,
        accept: impl Fn(TcpStream) -> io::Result<S> + Send + 'static,
        respond: impl Fn(usize) -> (u16, String) + Send + 'static,
    ) -> Self {
        Self::serve(scheme, accept, "", move |index, _| respond(index))
    }

    pub fn routing(respond: impl Fn(&str) -> (u16, String) + Send + 'static) -> Self {
        Self::serve("http", Ok, "", move |_, request_line| respond(request_line))
    }

    pub fn with_header(header: &'static str, body: String) -> Self {
        Self::serve("http", Ok, header, move |_, _| (200, body.clone()))
    }

    fn serve<S: Read + Write>(
        scheme: &str,
        accept: impl Fn(TcpStream) -> io::Result<S> + Send + 'static,
        header: &'static str,
        respond: impl Fn(usize, &str) -> (u16, String) + Send + 'static,
    ) -> Self {
        Self::responding(scheme, accept, move |i, line| {
            let (code, body) = respond(i, line);
            (code, header.to_owned(), body)
        })
    }

    pub fn responding<S: Read + Write>(
        scheme: &str,
        accept: impl Fn(TcpStream) -> io::Result<S> + Send + 'static,
        respond: impl Fn(usize, &str) -> (u16, String, String) + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("{scheme}://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = accept(stream.unwrap()) else {
                    continue;
                };
                let Ok(request) = read_request(&mut stream) else {
                    continue;
                };
                let request_line = request.request_line.clone();
                let index = {
                    let mut all = recorded.lock().unwrap();
                    all.push(request);
                    all.len() - 1
                };
                let (status, header, body) = respond(index, &request_line);
                if status == 0 {
                    continue;
                }
                let head = format!(
                    "HTTP/1.1 {status} Fake\r\n{header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
                let _ = stream.flush();
            }
        });
        Self { url, requests }
    }

    pub fn serving(rows: Vec<Value>) -> Self {
        let body = Value::Array(rows).to_string();
        Self::start(move |_| (200, body.clone()))
    }

    pub fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    pub fn first_request_at(&self) -> Instant {
        self.requests.lock().unwrap()[0].arrived
    }

    pub fn request_lines(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.request_line.clone())
            .collect()
    }

    pub fn first_sql(&self) -> String {
        let requests = self.requests.lock().unwrap();
        let request = requests.first().unwrap();
        assert!(
            request.request_line.starts_with("POST /api/query "),
            "{}",
            request.request_line
        );
        let body: Value = serde_json::from_str(&request.body).unwrap();
        body["query"].as_str().unwrap().to_owned()
    }
}

pub fn clickhouse_body(rows: Vec<Value>) -> String {
    serde_json::json!({
        "meta": [],
        "data": rows,
        "rows": rows.len(),
        "statistics": {"elapsed": 0.001, "rows_read": 0, "bytes_read": 0},
    })
    .to_string()
}

pub struct ClickHouseQuery {
    pub path: String,
    pub sql: String,
    pub url_fields: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
}

impl ClickHouseQuery {
    pub fn param(&self, name: &str) -> Option<&str> {
        let key = format!("param_{name}");
        self.url_fields
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn params(&self) -> Vec<(String, String)> {
        self.url_fields
            .iter()
            .filter_map(|(k, v)| Some((k.strip_prefix("param_")?.to_owned(), v.clone())))
            .collect()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap());
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap()
}

impl FakeImbh {
    pub fn clickhouse_queries(&self) -> Vec<ClickHouseQuery> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| {
                let mut parts = request.request_line.split(' ');
                assert_eq!(parts.next(), Some("POST"), "{}", request.request_line);
                let target = parts.next().unwrap();
                let (path, query) = target.split_once('?').unwrap_or((target, ""));
                ClickHouseQuery {
                    path: path.to_owned(),
                    sql: request.body.clone(),
                    url_fields: query
                        .split('&')
                        .filter(|field| !field.is_empty())
                        .map(|field| {
                            let (k, v) = field.split_once('=').unwrap_or((field, ""));
                            (percent_decode(k), percent_decode(v))
                        })
                        .collect(),
                    headers: request.headers.clone(),
                }
            })
            .collect()
    }
}

fn read_request(stream: &mut impl Read) -> io::Result<Recorded> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let arrived = Instant::now();
    let mut content_length = 0;
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap();
            }
            headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    let mut body = vec![0; content_length];
    reader.read_exact(&mut body)?;
    Ok(Recorded {
        request_line: request_line.trim_end().to_owned(),
        headers,
        body: String::from_utf8(body).unwrap(),
        arrived,
    })
}

static FIRST_RUN: Once = Once::new();

pub fn warm_up() {
    FIRST_RUN.call_once(|| {
        let version = Command::new(env!("CARGO_BIN_EXE_revgate"))
            .arg("--version")
            .output()
            .unwrap();
        assert!(version.status.success());
    });
}

pub fn run_with_env(args: &[String], vars: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_revgate"));
    command.args(args);
    with_env(&mut command, vars).output().unwrap()
}

const ON_TERMINAL: &str = "
import os, pty, sys, tty
pid, fd = pty.fork()
if pid == 0:
    tty.setraw(1)
    os.execv(sys.argv[1], sys.argv[1:])
out = b''
while True:
    try:
        chunk = os.read(fd, 65536)
    except OSError:
        break
    if not chunk:
        break
    out += chunk
_, status = os.waitpid(pid, 0)
sys.stdout.buffer.write(out)
sys.exit(os.waitstatus_to_exitcode(status))
";

pub fn on_terminal(args: &[String], vars: &[(&str, &str)]) -> (Option<i32>, String) {
    let mut command = Command::new("python3");
    command
        .args(["-I", "-c", ON_TERMINAL, env!("CARGO_BIN_EXE_revgate")])
        .args(args)
        .env_remove("NO_COLOR")
        .env("TERM", "xterm-256color");
    let output = with_env(&mut command, vars).output().unwrap();
    (
        output.status.code(),
        String::from_utf8(output.stdout).unwrap(),
    )
}

pub fn with_env<'a>(command: &'a mut Command, vars: &[(&str, &str)]) -> &'a mut Command {
    warm_up();
    command
        .env_remove("REVGATE_PROMETHEUS_PROFILE")
        .env_remove("REVGATE_METRICS_TENANT")
        .env_remove("REVGATE_PROMETHEUS_TOKEN")
        .env_remove("REVGATE_IMBH_URL")
        .env_remove("REVGATE_IMBH_CA_FILE")
        .env_remove("REVGATE_STORE")
        .env_remove("REVGATE_CLICKHOUSE_URL")
        .env_remove("REVGATE_CLICKHOUSE_CA_FILE")
        .env_remove("REVGATE_CLICKHOUSE_DATABASE")
        .env_remove("REVGATE_CLICKHOUSE_TABLE")
        .env_remove("REVGATE_CLICKHOUSE_USER")
        .env_remove("REVGATE_CLICKHOUSE_PASSWORD")
        .env_remove("REVGATE_CLUSTER")
        .env_remove("REVGATE_OUTPUT")
        .env_remove("KUBERNETES_SERVICE_HOST")
        .env_remove("KUBERNETES_SERVICE_PORT")
        .env(
            "KUBECONFIG",
            Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-kubeconfig"),
        )
        .envs(vars.iter().copied())
}

pub fn with_output(args: &[String], format: &str) -> Vec<String> {
    let mut args = args.to_vec();
    match args.iter().position(|a| a == "--output") {
        Some(at) => args[at + 1] = format.to_owned(),
        None => args.extend(["--output".to_owned(), format.to_owned()]),
    }
    args
}

pub fn is_hidden(c: char) -> bool {
    (c.is_control() && c != '\n')
        || matches!(
            c,
            '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}

pub fn text_stdout(output: &Output) -> String {
    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    assert!(
        serde_json::from_str::<Value>(&stdout).is_err(),
        "stdout is JSON: {stdout}"
    );
    let hidden: Vec<char> = stdout.chars().filter(|c| is_hidden(*c)).collect();
    assert!(hidden.is_empty(), "stdout holds {hidden:?}: {stdout}");
    stdout
}

pub fn field<'a>(text: &'a str, label: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        line.trim_start()
            .strip_prefix(label)
            .filter(|rest| rest.starts_with("  "))
            .map(str::trim)
    })
}

pub fn row<'a>(text: &'a str, first: &str) -> Vec<&'a str> {
    text.lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find(|words| words.first() == Some(&first))
        .unwrap_or_else(|| panic!("no line starts with {first}: {text}"))
}

pub fn next_commands(text: &str) -> Vec<&str> {
    text.lines()
        .skip_while(|line| *line != "next")
        .skip(1)
        .map(str::trim)
        .collect()
}

pub fn assert_rate(shown: &str, http_5xx: &Value, observed: &Value) {
    let shown: f64 = shown.strip_suffix('%').unwrap().parse().unwrap();
    let rate = http_5xx.as_f64().unwrap() * 100.0 / observed.as_f64().unwrap();
    assert!((shown - rate).abs() <= 0.005, "{shown} is not {rate}");
}

pub fn json_stdout(output: &Output, schema: &Value) -> Value {
    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    assert_eq!(stdout.trim_end().lines().count(), 1, "stdout: {stdout}");
    let value: Value = serde_json::from_str(&stdout).unwrap();
    assert_conforms_to_schema(&value, schema);
    value
}

pub fn assert_conforms_to_schema(output: &Value, schema: &Value) {
    let validator = jsonschema::validator_for(schema).unwrap();
    let errors: Vec<String> = validator
        .iter_errors(output)
        .map(|e| format!("{} at {}", e, e.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{output} breaks the schema: {errors:?}");
}

pub struct Listener {
    pub url: String,
    pub port: u16,
    connections: Arc<AtomicUsize>,
}

impl Listener {
    pub fn counting() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&connections);
        thread::spawn(move || {
            for stream in listener.incoming() {
                counted.fetch_add(1, Ordering::SeqCst);
                drop(stream);
            }
        });
        Self {
            url: format!("http://127.0.0.1:{port}"),
            port,
            connections,
        }
    }

    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

pub fn kubeconfig(name: &str, contexts: &[(&str, &str)], current: &str) -> PathBuf {
    let mut text = String::from("apiVersion: v1\nkind: Config\nclusters:\n");
    for (context, server) in contexts {
        text.push_str(&format!(
            "  - name: {context}\n    cluster:\n      server: {server}\n"
        ));
    }
    text.push_str("users:\n  - name: tester\n    user:\n      token: test-token\ncontexts:\n");
    for (context, _) in contexts {
        text.push_str(&format!(
            "  - name: {context}\n    context:\n      cluster: {context}\n      user: tester\n"
        ));
    }
    text.push_str(&format!("current-context: {current}\n"));
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.kubeconfig"));
    fs::write(&path, text).unwrap();
    path
}

impl FakeImbh {
    pub fn get_requests(&self) -> Vec<(String, Vec<(String, String)>)> {
        self.request_lines()
            .iter()
            .map(|line| {
                let mut parts = line.split(' ');
                assert_eq!(parts.next(), Some("GET"), "{line}");
                let target = parts.next().unwrap();
                let (path, query) = target.split_once('?').unwrap_or((target, ""));
                let fields = query
                    .split('&')
                    .filter(|field| !field.is_empty())
                    .map(|field| {
                        let (key, value) = field.split_once('=').unwrap_or((field, ""));
                        (percent_decode(key), percent_decode(value))
                    })
                    .collect();
                (path.to_owned(), fields)
            })
            .collect()
    }
}

pub fn assert_query_failure(output: &Output, schema: &Value) -> Value {
    assert_eq!(output.status.code(), Some(4));
    let report = json_stdout(output, schema);
    assert_eq!(report["status"], "query_failed");
    report
}

pub fn closed_endpoint() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

pub fn assert_imbh_error(run: impl FnOnce(&str) -> Output, schema: &Value) {
    let imbh = FakeImbh::start(|_| (400, r#"{"error":"boom"}"#.to_owned()));
    let report = assert_query_failure(&run(&imbh.url), schema);
    let error = report["error"].as_str().unwrap();
    assert!(error.contains("400") && error.contains("boom"), "{error}");
    assert_eq!(imbh.request_count(), 1);
}

pub fn assert_imbh_timeout(run: impl FnOnce(&str) -> Output, schema: &Value) {
    use std::time::Duration;

    let imbh = FakeImbh::start(|_| {
        thread::sleep(Duration::from_secs(8));
        (200, "[]".to_owned())
    });

    warm_up();
    let started = Instant::now();
    let output = run(&imbh.url);
    let elapsed = started.elapsed();

    assert_query_failure(&output, schema);
    assert!(elapsed < Duration::from_millis(3800), "took {elapsed:?}");
    assert!(
        imbh.first_request_at().elapsed() < Duration::from_secs(3),
        "the command ran past --timeout 3s after its query"
    );
    assert_eq!(imbh.request_count(), 1);
}
