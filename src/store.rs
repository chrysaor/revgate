//! The trace store that a command reads, imbhd or ClickHouse: the queries that every store
//! answers, the HTTP call that both stores share, and the polling loop.

use std::fmt;
#[cfg(feature = "tls")]
use std::fs::File;
#[cfg(feature = "tls")]
use std::io::Read;
use std::num::NonZeroU64;
use std::thread;
use std::time::{Duration, Instant};

use crate::diagnosis::ObservedSpans;
use crate::domain::{
    CountedRequests, DeploymentName, LiveWindow, Namespace, Revision, Route, RouteObservation,
    RoutedSpan, Routes, RunId, TimedSpan, TraceId,
};
use crate::trace::TraceSpan;

const BODY_LIMIT: u64 = 256 * 1024 * 1024;
const ERROR_BODY_PREVIEW: usize = 200;
const MAX_CLOSING_RESERVE: Duration = Duration::from_millis(250);
#[cfg(feature = "tls")]
const CA_FILE_LIMIT: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryError {
    message: String,
    timed_out: bool,
}

impl QueryError {
    pub(crate) fn new(message: String) -> Self {
        Self {
            message,
            timed_out: false,
        }
    }

    fn transport(context: String, error: &ureq::Error) -> Self {
        Self {
            message: format!("{context}: {error}"),
            timed_out: matches!(error, ureq::Error::Timeout(_)),
        }
    }
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for QueryError {}

/// Selects the SERVER spans of one test run on the routes of one Deployment.
#[derive(Debug, Clone)]
pub struct SpanQuery {
    pub namespace: Namespace,
    pub deployment: DeploymentName,
    pub run_id: RunId,
    pub routes: Routes,
    pub baseline: Revision,
    pub candidate: Revision,
    pub durations: DurationColumn,
}

/// Selects the live traffic of two revisions on the routes of one Deployment in a time
/// window, without a run ID, for `compare --live`.
#[derive(Debug, Clone)]
pub struct LiveQuery {
    pub namespace: Namespace,
    pub deployment: DeploymentName,
    pub routes: Routes,
    pub baseline: Revision,
    pub candidate: Revision,
    pub window: LiveWindow,
}

/// Whether the query of `compare` selects the duration of each span, which it does only when
/// a p95 latency limit is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurationColumn {
    Skip,
    Read,
}

/// Selects the SERVER spans of one Deployment, of one test run and one route when they are
/// given.
#[derive(Debug, Clone)]
pub struct RevisionQuery {
    pub namespace: Namespace,
    pub deployment: DeploymentName,
    pub run_id: Option<RunId>,
    pub route: Option<Route>,
}

/// The most rows that `doctor` reads. The query asks for one more row, to tell whether the
/// store holds more.
pub const DOCTOR_ROW_LIMIT: usize = 10_000;

/// Selects the latest SERVER spans of one Deployment for `doctor`, of one route when it is
/// given. When a run is given, it selects the spans of that run and the spans that have no
/// run ID.
#[derive(Debug, Clone)]
pub struct DoctorQuery {
    pub namespace: Namespace,
    pub deployment: DeploymentName,
    pub run_id: Option<RunId>,
    pub route: Option<Route>,
}

/// Selects every stored row of one trace.
#[derive(Debug, Clone)]
pub struct TraceQuery {
    pub trace_id: TraceId,
}

/// A store of OpenTelemetry spans that answers the four queries of revgate. Each store
/// selects the same columns with the same meaning, and `crate::rows` turns them into spans.
pub trait TraceStore {
    /// The name of the store in messages, such as `IMBH`.
    fn name(&self) -> &'static str;

    fn spans(&self, query: &SpanQuery, timeout: Duration) -> Result<Vec<RoutedSpan>, QueryError>;

    fn timed_spans(
        &self,
        query: &RevisionQuery,
        timeout: Duration,
    ) -> Result<Vec<TimedSpan>, QueryError>;

    fn observed_spans(
        &self,
        query: &DoctorQuery,
        timeout: Duration,
    ) -> Result<ObservedSpans, QueryError>;

    fn trace_spans(
        &self,
        query: &TraceQuery,
        timeout: Duration,
    ) -> Result<Vec<TraceSpan>, QueryError>;
}

/// The CA certificates of `--imbh-ca-file` or `--clickhouse-ca-file`. A TLS connection to
/// the store trusts them in place of the Mozilla root certificates built into revgate.
#[cfg(feature = "tls")]
#[derive(Debug, Clone)]
pub struct CaCertificates(Vec<ureq::tls::Certificate<'static>>);

/// A build without TLS holds no CA certificates.
#[cfg(not(feature = "tls"))]
#[derive(Debug, Clone)]
pub enum CaCertificates {}

#[cfg(feature = "tls")]
impl CaCertificates {
    /// Reads every certificate of a PEM file of at most 1 MiB. A file that cannot be read,
    /// is larger, does not parse as PEM, or holds no certificate is an error.
    pub fn read(path: &str) -> Result<Self, String> {
        let mut pem = Vec::new();
        File::open(path)
            .and_then(|file| file.take(CA_FILE_LIMIT + 1).read_to_end(&mut pem))
            .map_err(|e| format!("cannot read {path}: {e}"))?;
        if pem.len() as u64 > CA_FILE_LIMIT {
            return Err(format!("{path} is larger than 1 MiB"));
        }
        let mut certificates = Vec::new();
        for item in ureq::tls::parse_pem(&pem) {
            match item {
                Ok(ureq::tls::PemItem::Certificate(certificate)) => certificates.push(certificate),
                Ok(_) => {}
                Err(_) => return Err(format!("{path} is not valid PEM")),
            }
        }
        if certificates.is_empty() {
            return Err(format!("{path} holds no PEM certificate"));
        }
        Ok(Self(certificates))
    }

    fn trust(&self, config: AgentConfig) -> AgentConfig {
        config.tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::new_with_certs(&self.0))
                .build(),
        )
    }
}

#[cfg(not(feature = "tls"))]
impl CaCertificates {
    /// Rejects every file, because this build cannot use one.
    pub fn read(_path: &str) -> Result<Self, String> {
        Err("this build of revgate has no TLS support, so it takes no CA file".to_owned())
    }

    fn trust(&self, _config: AgentConfig) -> AgentConfig {
        match *self {}
    }
}

type AgentConfig = ureq::config::ConfigBuilder<ureq::typestate::AgentScope>;

/// The HTTP agent of a store: a status other than 2xx is an answer, and an `https://` store
/// must chain to the CA certificates when they are given.
pub(crate) fn agent(ca_certificates: Option<&CaCertificates>) -> ureq::Agent {
    let config = ureq::Agent::config_builder().http_status_as_error(false);
    let config = match ca_certificates {
        Some(certificates) => certificates.trust(config),
        None => config,
    };
    config.build().into()
}

/// Sends one query to `url` and returns the body of a 2xx answer, read up to 256 MiB within
/// `timeout`. Messages name the store and `url`, never the headers or the query of the
/// request.
pub(crate) fn send(
    store: &str,
    url: &str,
    request: ureq::RequestBuilder<ureq::typestate::WithBody>,
    body: &str,
    timeout: Duration,
) -> Result<String, QueryError> {
    let response = request
        .config()
        .timeout_global(Some(timeout))
        .build()
        .send(body)
        .map_err(|e| QueryError::transport(format!("{store} request to {url} failed"), &e))?;
    answer(store, url, response)
}

/// Sends one GET to `url` as `send` does. A 404 answer is `None`.
pub(crate) fn get(
    store: &str,
    url: &str,
    request: ureq::RequestBuilder<ureq::typestate::WithoutBody>,
    timeout: Duration,
) -> Result<Option<String>, QueryError> {
    let response = request
        .config()
        .timeout_global(Some(timeout))
        .build()
        .call()
        .map_err(|e| QueryError::transport(format!("{store} request to {url} failed"), &e))?;
    if response.status() == ureq::http::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    answer(store, url, response).map(Some)
}

fn answer(
    store: &str,
    url: &str,
    mut response: ureq::http::Response<ureq::Body>,
) -> Result<String, QueryError> {
    let status = response.status();
    if status.is_success()
        && (status != ureq::http::StatusCode::OK
            || response
                .headers()
                .contains_key("X-ClickHouse-Exception-Code"))
    {
        return Err(QueryError::new(format!(
            "{store} returned an incomplete response"
        )));
    }
    let text = response
        .body_mut()
        .with_config()
        .limit(BODY_LIMIT)
        .read_to_string()
        .map_err(|e| QueryError::transport(format!("reading the {store} response failed"), &e))?;
    if !status.is_success() {
        let preview: String = text.chars().take(ERROR_BODY_PREVIEW).collect();
        let preview = crate::trace::clean(&preview);
        return Err(QueryError::new(format!(
            "{store} answered {} at {url}: {preview}",
            status.as_u16()
        )));
    }
    Ok(text)
}

fn remaining(deadline: Instant) -> Result<Duration, QueryError> {
    budget(deadline, Instant::now())
}

pub fn budget(deadline: Instant, now: Instant) -> Result<Duration, QueryError> {
    let remaining = deadline.saturating_duration_since(now);
    if remaining.is_zero() {
        return Err(QueryError {
            message: "the timeout ran out before the operation completed".to_owned(),
            timed_out: true,
        });
    }
    Ok(remaining)
}

fn observe(
    store: &dyn TraceStore,
    query: &SpanQuery,
    deadline: Instant,
) -> Result<Vec<RouteObservation>, QueryError> {
    let spans = store.spans(query, remaining(deadline)?)?;
    Ok(RouteObservation::of_routes(
        &query.routes,
        &query.baseline,
        &query.candidate,
        &spans,
    ))
}

fn progress(attempt: u32, observations: &[RouteObservation], expected: NonZeroU64, unit: &str) {
    match observations {
        [one] => eprintln!(
            "revgate: query {attempt}: baseline {} observed {}/{expected}, candidate {} observed {}/{expected}",
            one.observation.baseline.revision,
            one.observation.baseline.observed,
            one.observation.candidate.revision,
            one.observation.candidate.observed,
        ),
        all => eprintln!(
            "revgate: query {attempt}: {} of {} routes have {expected} {unit} of each revision",
            all.iter()
                .filter(|o| o.observation.is_sufficient(expected))
                .count(),
            all.len(),
        ),
    }
}

fn sufficient(observations: &[RouteObservation], expected: NonZeroU64) -> bool {
    observations
        .iter()
        .all(|o| o.observation.is_sufficient(expected))
}

/// The part of `--timeout` that a command leaves for the process to start, write
/// its report, and exit: a tenth of the timeout, at most 250 ms.
pub fn closing_reserve(timeout: Duration) -> Duration {
    (timeout / 10).min(MAX_CLOSING_RESERVE)
}

/// Observes until `done` holds or the polling time runs out, and returns the last
/// observation. Polling time is `timeout` minus the closing reserve. Once one observation has
/// succeeded, a later one cut off by the polling time ends polling instead of failing it.
fn poll_until<T>(
    observe: impl FnMut(Instant, u32) -> Result<T, QueryError>,
    done: impl Fn(&T) -> bool,
    timeout: Duration,
    interval: Duration,
) -> Result<T, QueryError> {
    poll_with_clock(observe, done, timeout, interval, Instant::now)
}

fn poll_with_clock<T>(
    mut observe: impl FnMut(Instant, u32) -> Result<T, QueryError>,
    done: impl Fn(&T) -> bool,
    timeout: Duration,
    interval: Duration,
    now: impl Fn() -> Instant,
) -> Result<T, QueryError> {
    let hard = now() + timeout;
    let deadline = hard - closing_reserve(timeout);
    let mut attempt = 1;
    let mut observation = observe(deadline, attempt)?;
    while !done(&observation) && now() + interval < deadline {
        thread::sleep(interval);
        attempt += 1;
        match observe(deadline, attempt) {
            Ok(next) => observation = next,
            Err(error) if error.timed_out => {
                eprintln!("revgate: query {attempt}: {error}; judging the last result");
                break;
            }
            Err(error) => return Err(error),
        }
    }
    if done(&observation) {
        budget(hard, now())?;
    }
    Ok(observation)
}

/// Queries until both revisions of every route reach `expected` spans or the polling time
/// runs out, and returns the last observation of each route. Polling time is `timeout` minus
/// the closing reserve. Once one query has succeeded, a later query cut off by the polling
/// time ends polling instead of failing it.
pub fn poll(
    store: &dyn TraceStore,
    query: &SpanQuery,
    expected: NonZeroU64,
    timeout: Duration,
    interval: Duration,
) -> Result<Vec<RouteObservation>, QueryError> {
    poll_until(
        |deadline, attempt| {
            let observations = observe(store, query, deadline)?;
            progress(attempt, &observations, expected, "spans");
            Ok(observations)
        },
        |observations| sufficient(observations, expected),
        timeout,
        interval,
    )
}

pub fn poll_probes(
    store: &dyn TraceStore,
    query: &SpanQuery,
    probes: Option<&crate::send::Probes>,
    expected: NonZeroU64,
    timeout: Duration,
    interval: Duration,
) -> Result<(Vec<RouteObservation>, bool), QueryError> {
    use crate::send::Match;
    let (observations, state) = poll_until(
        |deadline, attempt| {
            let spans = store.spans(query, remaining(deadline)?)?;
            let state = probes.map_or(Match::Invalid, |p| {
                p.check(&query.baseline, &query.candidate, &spans)
            });
            let observations = RouteObservation::of_routes(
                &query.routes,
                &query.baseline,
                &query.candidate,
                &spans,
            );
            progress(attempt, &observations, expected, "spans");
            Ok((observations, state))
        },
        |(_, state)| *state != Match::Missing,
        timeout,
        interval,
    )?;
    Ok((observations, state == Match::Complete))
}

fn with_counts(
    mut observations: Vec<RouteObservation>,
    counts: &[CountedRequests],
) -> Result<Vec<RouteObservation>, QueryError> {
    for route in &mut observations {
        route
            .apply_counts(counts)
            .ok_or_else(|| QueryError::new("metric request count overflow".to_owned()))?;
    }
    Ok(observations)
}

/// Polls as `poll` does, with the request counts of `count` in place of the span counts of
/// each route. The spans still give the failures and the durations. Polling also waits until
/// the counts are settled, so that a count that reached `expected` before the metrics of the
/// whole run arrived is not judged.
pub fn poll_counted(
    store: &dyn TraceStore,
    mut count: impl FnMut(&SpanQuery, Duration) -> Result<Vec<CountedRequests>, QueryError>,
    query: &SpanQuery,
    expected: NonZeroU64,
    timeout: Duration,
    interval: Duration,
) -> Result<Vec<RouteObservation>, QueryError> {
    poll_until(
        |deadline, attempt| {
            let observations = observe(store, query, deadline)?;
            let counts = count(query, remaining(deadline)?)?;
            let counted = with_counts(observations, &counts)?;
            let settled = CountedRequests::all_settled(&counts);
            progress(attempt, &counted, expected, "requests");
            if !settled {
                eprintln!(
                    "revgate: query {attempt}: the metrics have not reached the end of the run yet"
                );
            }
            Ok((counted, settled))
        },
        |(observations, settled)| *settled && sufficient(observations, expected),
        timeout,
        interval,
    )
    .map(|(observations, _)| observations)
}

/// Queries the live traffic of `query` until every series of the metrics has a point at or
/// after the end of the window, or the polling time runs out, and returns the last
/// observation of each route. The window is fixed, so a revision with fewer requests than
/// `expected` is not waited for. `spans` gives the evidence and `count` the requests.
pub fn poll_live(
    spans: impl Fn(&LiveQuery, Duration) -> Result<Vec<RoutedSpan>, QueryError>,
    mut count: impl FnMut(&LiveQuery, Duration) -> Result<Vec<CountedRequests>, QueryError>,
    query: &LiveQuery,
    expected: NonZeroU64,
    timeout: Duration,
    interval: Duration,
) -> Result<Vec<RouteObservation>, QueryError> {
    poll_until(
        |deadline, attempt| {
            let failed = spans(query, remaining(deadline)?)?;
            let counts = count(query, remaining(deadline)?)?;
            let observations = RouteObservation::of_routes(
                &query.routes,
                &query.baseline,
                &query.candidate,
                &failed,
            );
            let counted = with_counts(observations, &counts)?;
            let settled = CountedRequests::all_settled(&counts);
            progress(attempt, &counted, expected, "requests");
            if !settled {
                eprintln!(
                    "revgate: query {attempt}: the metrics have not reached the end of the window yet"
                );
            }
            Ok((counted, settled))
        },
        |(_, settled)| *settled,
        timeout,
        interval,
    )
    .map(|(observations, _)| observations)
}

/// Queries once for `revisions` and returns the distinct spans. The query is cut off at
/// `timeout` minus the closing reserve.
pub fn query_once(
    store: &dyn TraceStore,
    query: &RevisionQuery,
    timeout: Duration,
) -> Result<Vec<TimedSpan>, QueryError> {
    store.timed_spans(query, timeout - closing_reserve(timeout))
}

/// Queries once for `doctor`. The query is cut off at `timeout` minus the closing reserve.
pub fn observe_once(
    store: &dyn TraceStore,
    query: &DoctorQuery,
    timeout: Duration,
) -> Result<ObservedSpans, QueryError> {
    store.observed_spans(query, timeout - closing_reserve(timeout))
}

/// Queries the rows of one trace once and returns its distinct spans. The query is cut off
/// at `timeout` minus the closing reserve.
pub fn query_trace(
    store: &dyn TraceStore,
    query: &TraceQuery,
    timeout: Duration,
) -> Result<Vec<TraceSpan>, QueryError> {
    store.trace_spans(query, timeout - closing_reserve(timeout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polling_does_not_start_an_attempt_exactly_at_the_reserve() {
        let start = Instant::now();
        let timeout = Duration::from_millis(100);
        assert!(matches!(budget(start + timeout, start), Ok(left) if left == timeout));
        let result = poll_with_clock(
            |_, attempt| {
                assert_eq!(attempt, 1);
                Ok(42)
            },
            |_| false,
            timeout,
            Duration::from_millis(90),
            || start,
        );
        assert!(matches!(result, Ok(42)));
    }

    #[test]
    fn an_expired_incomplete_sample_remains_available_for_diagnosis() {
        let start = Instant::now();
        let clock = std::cell::Cell::new(start);
        let timeout = Duration::from_secs(1);
        let result = poll_with_clock(
            |_, _| {
                clock.set(start + timeout);
                Ok(7)
            },
            |_| false,
            timeout,
            Duration::ZERO,
            || clock.get(),
        );
        assert!(matches!(result, Ok(7)));
    }

    #[test]
    fn decoding_may_use_the_reserve_but_never_exhaust_the_hard_deadline() {
        let start = Instant::now();
        for millis in [89, 90, 99, 100, 101] {
            let clock = std::cell::Cell::new(start);
            let result = poll_with_clock(
                |deadline, _| {
                    assert_eq!(deadline, start + Duration::from_millis(90));
                    clock.set(start + Duration::from_millis(millis));
                    Ok(42)
                },
                |_| true,
                Duration::from_millis(100),
                Duration::ZERO,
                || clock.get(),
            );
            if millis < 100 {
                assert!(matches!(result, Ok(42)));
            } else {
                assert!(matches!(result, Err(e) if e.timed_out));
            }
        }
    }

    #[test]
    fn the_first_complete_observation_ends_polling_with_time_to_spare() {
        let result = poll_until(
            |_, attempt| {
                assert_eq!(attempt, 1);
                Ok(42)
            },
            |&value| value == 42,
            Duration::from_secs(30),
            Duration::ZERO,
        );
        assert!(matches!(result, Ok(42)));
    }

    #[test]
    fn the_closing_reserve_is_a_tenth_of_the_timeout_and_at_most_250_ms() {
        assert_eq!(
            closing_reserve(Duration::from_secs(1)),
            Duration::from_millis(100)
        );
        assert_eq!(
            closing_reserve(Duration::from_secs(30)),
            Duration::from_millis(250)
        );
    }
}
