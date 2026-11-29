#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Output};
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
                let index = {
                    let mut all = recorded.lock().unwrap();
                    all.push(request);
                    all.len() - 1
                };
                let (status, body) = respond(index);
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
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap();
            }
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

pub fn run_with_env(args: &[String], vars: &[(&str, &str)]) -> Output {
    FIRST_RUN.call_once(|| {
        let version = Command::new(env!("CARGO_BIN_EXE_revgate"))
            .arg("--version")
            .output()
            .unwrap();
        assert!(version.status.success());
    });
    let mut command = Command::new(env!("CARGO_BIN_EXE_revgate"));
    command
        .args(args)
        .env_remove("REVGATE_IMBH_URL")
        .env_remove("REVGATE_IMBH_CA_FILE")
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
