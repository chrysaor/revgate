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
        Self::serve(scheme, accept, move |index, _| respond(index))
    }

    pub fn routing(respond: impl Fn(&str) -> (u16, String) + Send + 'static) -> Self {
        Self::serve("http", Ok, move |_, request_line| respond(request_line))
    }

    fn serve<S: Read + Write>(
        scheme: &str,
        accept: impl Fn(TcpStream) -> io::Result<S> + Send + 'static,
        respond: impl Fn(usize, &str) -> (u16, String) + Send + 'static,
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
                let (status, body) = respond(index, &request_line);
                let head = format!(
                    "HTTP/1.1 {status} Fake\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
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

fn read_request(stream: &mut impl Read) -> io::Result<Recorded> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let arrived = Instant::now();
    let mut content_length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; content_length];
    reader.read_exact(&mut body)?;
    Ok(Recorded {
        request_line: request_line.trim_end().to_owned(),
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
    warm_up();
    let mut command = Command::new(env!("CARGO_BIN_EXE_revgate"));
    command
        .args(args)
        .env_remove("REVGATE_IMBH_URL")
        .env_remove("REVGATE_IMBH_CA_FILE")
        .env_remove("REVGATE_CLUSTER")
        .env_remove("KUBERNETES_SERVICE_HOST")
        .env_remove("KUBERNETES_SERVICE_PORT")
        .env(
            "KUBECONFIG",
            Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-kubeconfig"),
        )
        .envs(vars.iter().copied());
    command.output().unwrap()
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
