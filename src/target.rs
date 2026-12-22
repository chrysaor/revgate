//! The boundary to the app under test: `send` sends its requests there and reads the status
//! and the `x-revgate-revision` header of each response.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use ureq::AsSendBody;
use ureq::http::{HeaderName, HeaderValue, Method, Request, Uri};

use crate::domain::{HttpStatus, Revision, RunId, TraceId};
use crate::send::{Answer, Outcome};
use crate::store::closing_reserve;

/// The request header that carries the run ID, which the app records as `revgate.run_id`.
pub const RUN_ID_HEADER: &str = "x-revgate-run-id";
/// The response header that names the revision that answered.
pub const REVISION_HEADER: &str = "x-revgate-revision";
const TRACEPARENT_HEADER: &str = "traceparent";
/// Headers that revgate sets, or that would describe a body that `send` never sends.
const RESERVED_HEADERS: [&str; 4] = [
    RUN_ID_HEADER,
    TRACEPARENT_HEADER,
    "content-length",
    "transfer-encoding",
];

#[cfg(feature = "tls")]
const URL_SCHEMES: &[&str] = &["http", "https"];
#[cfg(feature = "tls")]
const URL_RULE: &str = "URL must start with http:// or https:// and name a host";
#[cfg(not(feature = "tls"))]
const URL_SCHEMES: &[&str] = &["http"];
#[cfg(not(feature = "tls"))]
const URL_RULE: &str =
    "URL must start with http:// and name a host: this build of revgate has no TLS support";

/// The URL of the app under test, with a scheme that this build can send to and a host.
#[derive(Debug, Clone)]
pub struct Url(Uri);

impl Url {
    pub fn parse(value: &str) -> Result<Self, String> {
        let uri: Uri = value.parse().map_err(|_| URL_RULE.to_owned())?;
        match (uri.scheme_str(), uri.host()) {
            (Some(scheme), Some(host)) if URL_SCHEMES.contains(&scheme) && !host.is_empty() => {
                Ok(Self(uri))
            }
            _ => Err(URL_RULE.to_owned()),
        }
    }
}

/// One header that every request carries. Its value is marked sensitive, so it never
/// shows in debug output.
#[derive(Debug, Clone)]
pub struct Header {
    name: HeaderName,
    value: HeaderValue,
}

impl Header {
    /// Parses `name=value`, split at the first `=`.
    pub fn parse(value: &str) -> Result<Self, String> {
        let (name, value) = value
            .split_once('=')
            .ok_or_else(|| "a header must be name=value".to_owned())?;
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| "a header name must be a non-empty HTTP token".to_owned())?;
        if RESERVED_HEADERS.contains(&name.as_str()) {
            return Err(format!(
                "revgate does not take the {name} header from --header"
            ));
        }
        let rule =
            || "a header value must be visible ASCII characters, spaces, and tabs".to_owned();
        if !value.is_ascii() {
            return Err(rule());
        }
        let mut value = HeaderValue::from_str(value).map_err(|_| rule())?;
        value.set_sensitive(true);
        Ok(Self { name, value })
    }
}

/// What `send` sends: `count` requests without a body, at most `concurrency` at once.
#[derive(Debug, Clone)]
pub struct Plan {
    pub url: Url,
    pub method: Method,
    pub headers: Vec<Header>,
    pub run_id: RunId,
    pub count: u64,
    pub concurrency: u64,
}

/// Sends the requests of the plan and returns the outcome of each sent request, in the order
/// they were sent. It stops sending when `timeout` minus the closing reserve runs out, and a
/// request still in flight then is cut off.
pub fn send(plan: &Plan, timeout: Duration) -> Vec<Outcome> {
    let deadline = Instant::now() + timeout - closing_reserve(timeout);
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .max_idle_connections(0)
        .max_idle_connections_per_host(0)
        .build()
        .into();
    let ids = RandomState::new();
    let next = AtomicU64::new(0);
    let worker = || {
        let mut outcomes = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let left = deadline.saturating_duration_since(Instant::now());
            if index >= plan.count || left.is_zero() {
                return outcomes;
            }
            outcomes.push((
                index,
                request(&agent, plan, trace_context(&ids, index), left),
            ));
        }
    };
    let mut sent: Vec<(u64, Outcome)> = thread::scope(|scope| {
        let workers: Vec<_> = (0..plan.concurrency.min(plan.count))
            .map(|_| scope.spawn(worker))
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_else(|p| std::panic::resume_unwind(p)))
            .collect()
    });
    sent.sort_by_key(|(index, _)| *index);
    sent.into_iter().map(|(_, outcome)| outcome).collect()
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipts {
    run_id: String,
    requested: u64,
    answers: Vec<(String, String, u16)>,
}

pub fn save_probes(
    file: std::fs::File,
    run: &RunId,
    requested: u64,
    outcomes: &[Outcome],
) -> Result<(), String> {
    let answers = outcomes
        .iter()
        .filter_map(|o| {
            let Outcome::Answered(a) = o else { return None };
            Some((
                a.trace_id.as_str().to_owned(),
                a.revision.as_ref()?.to_string(),
                a.status.code(),
            ))
        })
        .collect();
    serde_json::to_writer(
        file,
        &Receipts {
            run_id: run.to_string(),
            requested,
            answers,
        },
    )
    .map_err(|e| e.to_string())
}

pub fn load_probes(path: &std::path::Path, run: &RunId) -> Result<crate::send::Probes, String> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let invalid = "invalid or incomplete probe file";
    if !(1..=16_000_000).contains(&file.metadata().map_err(|e| e.to_string())?.len()) {
        return Err(invalid.into());
    }
    let data: Receipts = serde_json::from_reader(file.take(16_000_000)).map_err(|_| invalid)?;
    if data.run_id != run.as_str() {
        return Err("probe run ID mismatch".into());
    }
    let outcomes = data
        .answers
        .into_iter()
        .map(|(id, revision, code)| {
            Some(Outcome::Answered(Answer {
                trace_id: id.parse().ok()?,
                revision: Some(revision.parse().ok()?),
                status: HttpStatus::try_from(code).ok()?,
            }))
        })
        .collect::<Option<Vec<_>>>()
        .ok_or(invalid)?;
    crate::send::Probes::from_answers(data.requested, &outcomes).ok_or_else(|| invalid.to_owned())
}

/// A trace ID and a parent span ID for one request, from the keyed hash of its index. Both
/// are never zero, as W3C Trace Context requires.
fn trace_context(ids: &RandomState, index: u64) -> (TraceId, u64) {
    let high = ids.hash_one((index, 0u8));
    let low = ids.hash_one((index, 1u8));
    let span = ids.hash_one((index, 2u8));
    let trace = ((u128::from(high) << 64) | u128::from(low)).max(1);
    (TraceId::from(trace), span.max(1))
}

/// Whether a request of the method carries content, so that an empty one is sent as
/// `content-length: 0`. Other methods send no framing header at all.
fn carries_content(method: &Method) -> bool {
    [Method::POST, Method::PUT, Method::PATCH].contains(method)
}

fn run(
    agent: &ureq::Agent,
    request: Request<impl AsSendBody>,
    left: Duration,
) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    agent.run(
        agent
            .configure_request(request)
            .timeout_global(Some(left))
            .build(),
    )
}

fn request(
    agent: &ureq::Agent,
    plan: &Plan,
    (trace_id, span): (TraceId, u64),
    left: Duration,
) -> Outcome {
    let traceparent = format!("00-{}-{span:016x}-01", trace_id.as_str());
    let mut builder = Request::builder()
        .method(plan.method.clone())
        .uri(plan.url.0.clone())
        .header(RUN_ID_HEADER, plan.run_id.as_str())
        .header(TRACEPARENT_HEADER, traceparent);
    for header in &plan.headers {
        builder = builder.header(header.name.clone(), header.value.clone());
    }
    let request = match builder.body(()) {
        Ok(request) => request,
        Err(error) => return Outcome::Unanswered(format!("the request is not valid: {error}")),
    };
    let sent = if carries_content(&plan.method) {
        run(agent, request.map(|()| &[][..]), left)
    } else {
        run(agent, request, left)
    };
    let response = match sent {
        Ok(response) => response,
        Err(error) => return Outcome::Unanswered(error.to_string()),
    };
    let code = response.status().as_u16();
    let revision = response
        .headers()
        .get(REVISION_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<Revision>().ok());
    match HttpStatus::try_from(code) {
        Ok(status) => Outcome::Answered(Answer {
            trace_id,
            status,
            revision,
        }),
        Err(_) => Outcome::Unanswered(format!(
            "the app answered with status {code}, outside 100 to 599"
        )),
    }
}
