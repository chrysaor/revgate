//! The boundary to `imbhd`: SQL, `POST /api/query`, and row parsing.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fmt;
#[cfg(feature = "tls")]
use std::fs::File;
#[cfg(feature = "tls")]
use std::io::Read;
use std::num::NonZeroU64;
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::domain::{
    DeploymentName, HttpStatus, Namespace, Observation, Revision, Route, RunId, ServerSpan, SpanId,
    StartTime, TimedSpan, TraceId,
};

const STATUS_CODE_ATTRIBUTE: &str = "http.response.status_code";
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
    fn new(message: String) -> Self {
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

/// Selects the SERVER spans of one test run on one route of one Deployment.
#[derive(Debug, Clone)]
pub struct SpanQuery {
    pub namespace: Namespace,
    pub deployment: DeploymentName,
    pub run_id: RunId,
    pub route: Route,
    pub baseline: Revision,
    pub candidate: Revision,
}

fn sql_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

impl SpanQuery {
    pub fn sql(&self) -> String {
        let revision = "json_get_str(resource, 'k8s.pod.label.pod-template-hash')";
        format!(
            "SELECT hex(trace_id) AS trace_id, hex(span_id) AS span_id, {revision} AS revision, \
             json_get_num(attributes, {status}) AS http_status \
             FROM spans \
             WHERE kind = 'SERVER' \
             AND name = {route} \
             AND json_get_str(resource, 'k8s.namespace.name') = {namespace} \
             AND json_get_str(resource, 'k8s.deployment.name') = {deployment} \
             AND json_get_str(attributes, 'revgate.run_id') = {run_id} \
             AND {revision} IN ({baseline}, {candidate})",
            status = sql_literal(STATUS_CODE_ATTRIBUTE),
            route = sql_literal(self.route.as_str()),
            namespace = sql_literal(self.namespace.as_str()),
            deployment = sql_literal(self.deployment.as_str()),
            run_id = sql_literal(self.run_id.as_str()),
            baseline = sql_literal(self.baseline.as_str()),
            candidate = sql_literal(self.candidate.as_str()),
        )
    }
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

impl RevisionQuery {
    pub fn sql(&self) -> String {
        let revision = "json_get_str(resource, 'k8s.pod.label.pod-template-hash')";
        let mut sql = format!(
            "SELECT hex(trace_id) AS trace_id, hex(span_id) AS span_id, {revision} AS revision, \
             json_get_num(attributes, {status}) AS http_status, \
             arrow_cast(start_time, 'Int64') AS start_ns \
             FROM spans \
             WHERE kind = 'SERVER' \
             AND json_get_str(resource, 'k8s.namespace.name') = {namespace} \
             AND json_get_str(resource, 'k8s.deployment.name') = {deployment} \
             AND {revision} IS NOT NULL",
            status = sql_literal(STATUS_CODE_ATTRIBUTE),
            namespace = sql_literal(self.namespace.as_str()),
            deployment = sql_literal(self.deployment.as_str()),
        );
        if let Some(run_id) = &self.run_id {
            sql.push_str(&format!(
                " AND json_get_str(attributes, 'revgate.run_id') = {}",
                sql_literal(run_id.as_str())
            ));
        }
        if let Some(route) = &self.route {
            sql.push_str(&format!(" AND name = {}", sql_literal(route.as_str())));
        }
        sql
    }
}

/// Parses a `/api/query` response body of `RevisionQuery::sql` into one span per
/// `(trace_id, span_id)`, ordered by those IDs, with the rules of `parse_spans`. Rows of one
/// span that differ in start time are also an error.
pub fn parse_timed_spans(body: &str) -> Result<Vec<TimedSpan>, QueryError> {
    parse_distinct(
        body,
        parse_timed_row,
        |timed| &timed.span,
        describe_timed_span,
    )
}

#[derive(Deserialize)]
struct Row {
    trace_id: String,
    span_id: String,
    revision: String,
    http_status: Option<f64>,
}

/// `json_get_num` gives an `f64` for a JSON number and for a numeric string, and null otherwise.
fn http_status(value: Option<f64>) -> Result<HttpStatus, String> {
    let value = value.ok_or_else(|| {
        format!("{STATUS_CODE_ATTRIBUTE} is missing, or is neither a number nor a numeric string")
    })?;
    if value.fract() != 0.0 || !(0.0..=f64::from(u16::MAX)).contains(&value) {
        return Err(format!(
            "{STATUS_CODE_ATTRIBUTE} is not a whole number from 100 to 599: {value}"
        ));
    }
    HttpStatus::try_from(value as u16).map_err(|e| format!("{STATUS_CODE_ATTRIBUTE}: {e}"))
}

#[derive(Deserialize)]
struct TimedRow {
    #[serde(flatten)]
    row: Row,
    start_ns: i64,
}

fn parse_timed_row(timed: TimedRow) -> Result<TimedSpan, String> {
    Ok(TimedSpan {
        span: parse_row(timed.row)?,
        start_time: StartTime::from_unix_nanos(timed.start_ns),
    })
}

fn parse_row(row: Row) -> Result<ServerSpan, String> {
    Ok(ServerSpan {
        trace_id: row.trace_id.parse::<TraceId>()?,
        span_id: row.span_id.parse::<SpanId>()?,
        revision: row.revision.parse::<Revision>()?,
        http_status: http_status(row.http_status)?,
    })
}

fn describe_span(span: &ServerSpan) -> String {
    format!(
        "revision {} and status {}",
        span.revision,
        span.http_status.code()
    )
}

fn describe_timed_span(timed: &TimedSpan) -> String {
    format!(
        "revision {}, status {}, and start time {}",
        timed.span.revision,
        timed.span.http_status.code(),
        timed.start_time
    )
}

/// Parses rows into one record per `(trace_id, span_id)`, ordered by those IDs. Rows that
/// repeat a record give one record. Rows that share the IDs and differ are an error.
fn parse_distinct<R: DeserializeOwned, T: PartialEq>(
    body: &str,
    parse: impl Fn(R) -> Result<T, String>,
    span: impl Fn(&T) -> &ServerSpan,
    describe: impl Fn(&T) -> String,
) -> Result<Vec<T>, QueryError> {
    let rows: Vec<R> = serde_json::from_str(body)
        .map_err(|e| QueryError::new(format!("IMBH response is not an array of span rows: {e}")))?;
    let mut records = BTreeMap::new();
    for (index, row) in rows.into_iter().enumerate() {
        let record = parse(row).map_err(|e| QueryError::new(format!("IMBH row {index}: {e}")))?;
        let ids = (
            span(&record).trace_id.clone(),
            span(&record).span_id.clone(),
        );
        match records.entry(ids) {
            Entry::Vacant(entry) => {
                entry.insert(record);
            }
            Entry::Occupied(entry) if entry.get() == &record => {}
            Entry::Occupied(entry) => {
                let ((trace_id, span_id), earlier) = (entry.key(), entry.get());
                return Err(QueryError::new(format!(
                    "IMBH row {index}: trace_id {} span_id {} has {}, \
                     and an earlier row of the same span has {}",
                    trace_id.as_str(),
                    span_id.as_str(),
                    describe(&record),
                    describe(earlier),
                )));
            }
        }
    }
    Ok(records.into_values().collect())
}

/// Parses a `/api/query` response body of `SpanQuery::sql` into one span per
/// `(trace_id, span_id)`, ordered by those IDs. Rows that repeat a span with the same revision
/// and status give one span. Rows that share the IDs and differ in revision or status are an
/// error.
pub fn parse_spans(body: &str) -> Result<Vec<ServerSpan>, QueryError> {
    parse_distinct(body, parse_row, |span| span, describe_span)
}

/// The CA certificates of `--imbh-ca-file`. A TLS connection to `imbhd` trusts them in place
/// of the Mozilla root certificates built into revgate.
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

pub struct Client {
    agent: ureq::Agent,
    endpoint: String,
}

impl Client {
    pub fn new(base_url: &str, ca_certificates: Option<&CaCertificates>) -> Self {
        let config = ureq::Agent::config_builder().http_status_as_error(false);
        let config = match ca_certificates {
            Some(certificates) => certificates.trust(config),
            None => config,
        };
        Self {
            agent: config.build().into(),
            endpoint: format!("{}/api/query", base_url.trim_end_matches('/')),
        }
    }

    pub fn fetch(
        &self,
        query: &SpanQuery,
        timeout: Duration,
    ) -> Result<Vec<ServerSpan>, QueryError> {
        parse_spans(&self.post(&query.sql(), timeout)?)
    }

    pub fn fetch_timed(
        &self,
        query: &RevisionQuery,
        timeout: Duration,
    ) -> Result<Vec<TimedSpan>, QueryError> {
        parse_timed_spans(&self.post(&query.sql(), timeout)?)
    }

    fn post(&self, sql: &str, timeout: Duration) -> Result<String, QueryError> {
        let body = serde_json::json!({ "query": sql }).to_string();
        let mut response = self
            .agent
            .post(&self.endpoint)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .content_type("application/json")
            .send(body)
            .map_err(|e| {
                QueryError::transport(format!("IMBH request to {} failed", self.endpoint), &e)
            })?;
        let status = response.status();
        let text = response
            .body_mut()
            .with_config()
            .limit(BODY_LIMIT)
            .read_to_string()
            .map_err(|e| {
                QueryError::transport("reading the IMBH response failed".to_owned(), &e)
            })?;
        if !status.is_success() {
            let preview: String = text.chars().take(ERROR_BODY_PREVIEW).collect();
            return Err(QueryError::new(format!(
                "IMBH answered {} at {}: {preview}",
                status.as_u16(),
                self.endpoint
            )));
        }
        Ok(text)
    }
}

fn observe(
    client: &Client,
    query: &SpanQuery,
    expected: NonZeroU64,
    deadline: Instant,
    attempt: u32,
) -> Result<Observation, QueryError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(QueryError {
            message: "the timeout ran out before the query".to_owned(),
            timed_out: true,
        });
    }
    let spans = client.fetch(query, remaining)?;
    let observation = Observation::from_spans(&query.baseline, &query.candidate, &spans);
    eprintln!(
        "revgate: query {attempt}: baseline {} observed {}/{expected}, candidate {} observed {}/{expected}",
        observation.baseline.revision,
        observation.baseline.observed,
        observation.candidate.revision,
        observation.candidate.observed,
    );
    Ok(observation)
}

/// The part of `--timeout` that polling leaves for the process to start, write
/// its report, and exit: a tenth of the timeout, at most 250 ms.
fn closing_reserve(timeout: Duration) -> Duration {
    (timeout / 10).min(MAX_CLOSING_RESERVE)
}

/// Queries until both revisions reach `expected` spans or the polling time runs
/// out, and returns the last observation. Polling time is `timeout` minus the
/// closing reserve. Once one query has succeeded, a later query cut off by the
/// polling time ends polling instead of failing it.
pub fn poll(
    client: &Client,
    query: &SpanQuery,
    expected: NonZeroU64,
    timeout: Duration,
    interval: Duration,
) -> Result<Observation, QueryError> {
    let deadline = Instant::now() + timeout - closing_reserve(timeout);
    let mut attempt = 1;
    let mut observation = observe(client, query, expected, deadline, attempt)?;
    while !observation.is_sufficient(expected) && Instant::now() + interval < deadline {
        thread::sleep(interval);
        attempt += 1;
        match observe(client, query, expected, deadline, attempt) {
            Ok(next) => observation = next,
            Err(error) if error.timed_out => {
                eprintln!("revgate: query {attempt}: {error}; judging the last result");
                break;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(observation)
}

/// Queries once and returns the distinct spans. The query is cut off at `timeout` minus the
/// closing reserve.
pub fn query_once(
    client: &Client,
    query: &RevisionQuery,
    timeout: Duration,
) -> Result<Vec<TimedSpan>, QueryError> {
    client.fetch_timed(query, timeout - closing_reserve(timeout))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn row(trace: &str, span: &str, revision: &str, http_status: Value) -> Value {
        serde_json::json!({
            "trace_id": trace, "span_id": span, "revision": revision, "http_status": http_status
        })
    }

    fn one_row(http_status: Value) -> String {
        Value::Array(vec![row(
            &"a".repeat(32),
            &"1".repeat(16),
            "rev",
            http_status,
        )])
        .to_string()
    }

    #[test]
    fn the_status_is_the_whole_number_that_imbh_returns() {
        let body = Value::Array(vec![
            row(&"A".repeat(32), &"1".repeat(16), "rev", Value::from(503.0)),
            row(&"b".repeat(32), &"2".repeat(16), "rev", Value::from(200.0)),
        ])
        .to_string();
        let spans = parse_spans(&body).unwrap();
        let got: Vec<(&str, u16)> = spans
            .iter()
            .map(|s| (s.trace_id.as_str(), s.http_status.code()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("a".repeat(32).as_str(), 503),
                ("b".repeat(32).as_str(), 200)
            ]
        );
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

    #[test]
    fn a_row_with_a_status_outside_100_to_599_is_an_error() {
        for status in [0.0, 99.0, 600.0, 700.0, 65535.0, 70000.0, -1.0, 1e300] {
            assert!(
                parse_spans(&one_row(Value::from(status))).is_err(),
                "status {status} was accepted"
            );
        }
    }

    #[test]
    fn a_status_that_is_not_a_whole_number_is_an_error() {
        for status in [500.5, 99.5, 599.9, 200.000_001] {
            assert!(
                parse_spans(&one_row(Value::from(status))).is_err(),
                "status {status} was accepted"
            );
        }
    }

    #[test]
    fn a_row_without_a_status_code_is_an_error() {
        assert!(parse_spans(&one_row(Value::Null)).is_err());
        let body = serde_json::json!([{
            "trace_id": "a".repeat(32), "span_id": "1".repeat(16), "revision": "rev"
        }]);
        assert!(parse_spans(&body.to_string()).is_err());
    }

    fn timed_body(start_ns: Value) -> String {
        let mut row = row(&"A".repeat(32), &"1".repeat(16), "rev", Value::from(503.0));
        row["start_ns"] = start_ns;
        Value::Array(vec![row]).to_string()
    }

    #[test]
    fn a_conflict_names_both_rows_by_revision_and_status() {
        let body = Value::Array(vec![
            row(&"a".repeat(32), &"1".repeat(16), "rev", Value::from(200.0)),
            row(
                &"A".repeat(32),
                &"1".repeat(16),
                "other",
                Value::from(503.0),
            ),
        ])
        .to_string();
        assert_eq!(
            parse_spans(&body).unwrap_err().to_string(),
            format!(
                "IMBH row 1: trace_id {} span_id {} has revision other and status 503, \
                 and an earlier row of the same span has revision rev and status 200",
                "a".repeat(32),
                "1".repeat(16)
            )
        );
    }

    #[test]
    fn a_timed_conflict_names_both_rows_by_revision_status_and_start_time() {
        let mut later = row(&"a".repeat(32), &"1".repeat(16), "rev", Value::from(503.0));
        later["start_ns"] = Value::from(1_795_920_847_224_467_001i64);
        let mut earlier = row(&"a".repeat(32), &"1".repeat(16), "rev", Value::from(503.0));
        earlier["start_ns"] = Value::from(1_795_920_847_224_467_000i64);
        let body = Value::Array(vec![earlier, later]).to_string();
        assert_eq!(
            parse_timed_spans(&body).unwrap_err().to_string(),
            format!(
                "IMBH row 1: trace_id {} span_id {} has revision rev, status 503, \
                 and start time 2026-11-29T02:54:07.224467001Z, \
                 and an earlier row of the same span has revision rev, status 503, \
                 and start time 2026-11-29T02:54:07.224467000Z",
                "a".repeat(32),
                "1".repeat(16)
            )
        );
    }

    #[test]
    fn a_timed_row_keeps_its_span_and_its_start_time() {
        let spans =
            parse_timed_spans(&timed_body(Value::from(1_795_920_847_224_467_001i64))).unwrap();
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].span.trace_id.as_str(), "a".repeat(32));
        assert_eq!(spans[0].span.http_status.code(), 503);
        assert_eq!(
            spans[0].start_time,
            StartTime::from_unix_nanos(1_795_920_847_224_467_001)
        );
    }

    #[test]
    fn a_timed_row_without_a_whole_start_time_is_an_error() {
        for start_ns in [
            Value::Null,
            Value::from(1.5),
            Value::from("1795920847224467001"),
        ] {
            assert!(
                parse_timed_spans(&timed_body(start_ns.clone())).is_err(),
                "{start_ns}"
            );
        }
        assert!(parse_timed_spans(&one_row(Value::from(200.0))).is_err());
    }

    #[test]
    fn a_timed_row_follows_the_status_rules_of_compare() {
        for status in [
            Value::Null,
            Value::from(500.5),
            Value::from(99.0),
            Value::from(600.0),
        ] {
            let mut row = row(&"a".repeat(32), &"1".repeat(16), "rev", status.clone());
            row["start_ns"] = Value::from(1);
            assert!(
                parse_timed_spans(&Value::Array(vec![row]).to_string()).is_err(),
                "{status}"
            );
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod properties {
    use std::collections::BTreeSet;
    use std::str::FromStr;

    use proptest::prelude::*;
    use proptest::test_runner::Config;
    use serde_json::Value;

    use super::*;

    fn config() -> Config {
        Config {
            failure_persistence: None,
            max_shrink_iters: 128,
            ..Config::default()
        }
    }

    fn split_literals(sql: &str) -> Option<(String, Vec<String>)> {
        let mut skeleton = String::new();
        let mut literals = Vec::new();
        let mut chars = sql.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '\'' {
                skeleton.push(c);
                continue;
            }
            skeleton.push('?');
            let mut literal = String::new();
            loop {
                match chars.next()? {
                    '\'' if chars.peek() == Some(&'\'') => {
                        chars.next();
                        literal.push('\'');
                    }
                    '\'' => break,
                    other => literal.push(other),
                }
            }
            literals.push(literal);
        }
        Some((skeleton, literals))
    }

    fn token<T: FromStr<Err = String> + fmt::Debug>() -> impl Strategy<Value = T> {
        "[A-Za-z0-9._-]{1,63}".prop_map(|s| s.parse().unwrap())
    }

    fn route() -> impl Strategy<Value = Route> {
        prop_oneof![any::<String>(), "[ -~]{1,40}", "('|[a-z /]){1,20}"]
            .prop_filter_map("not a route", |s| s.parse().ok())
    }

    fn span_query() -> impl Strategy<Value = SpanQuery> {
        (token(), token(), token(), route(), token(), token()).prop_map(
            |(namespace, deployment, run_id, route, baseline, candidate)| SpanQuery {
                namespace,
                deployment,
                run_id,
                route,
                baseline,
                candidate,
            },
        )
    }

    fn reference_query() -> SpanQuery {
        SpanQuery {
            namespace: "demo".parse().unwrap(),
            deployment: "checkout".parse().unwrap(),
            run_id: "smoke-42".parse().unwrap(),
            route: "GET /checkout".parse().unwrap(),
            baseline: "aaaaaaaaaa".parse().unwrap(),
            candidate: "bbbbbbbbbb".parse().unwrap(),
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
    struct Span {
        trace: u8,
        span: u8,
        revision: u8,
        status: u16,
    }

    const REVISIONS: [&str; 3] = ["base", "cand", "other"];

    fn spans() -> impl Strategy<Value = Vec<Span>> {
        proptest::collection::btree_map((0u8..8, 0u8..4), (0u8..3, 100u16..600), 0..24).prop_map(
            |spans| {
                spans
                    .into_iter()
                    .map(|((trace, span), (revision, status))| Span {
                        trace,
                        span,
                        revision,
                        status,
                    })
                    .collect()
            },
        )
    }

    fn ids(span: &Span) -> (String, String) {
        (
            format!("{:032x}", u128::from(span.trace) * 0xabc_def),
            format!("{:016x}", u64::from(span.span) * 0xfed),
        )
    }

    fn row(span: &Span, upper_case: bool) -> Value {
        let (trace_id, span_id) = ids(span);
        let (trace_id, span_id) = if upper_case {
            (trace_id.to_uppercase(), span_id.to_uppercase())
        } else {
            (trace_id, span_id)
        };
        serde_json::json!({
            "trace_id": trace_id,
            "span_id": span_id,
            "revision": REVISIONS[usize::from(span.revision)],
            "http_status": f64::from(span.status),
        })
    }

    fn resent_rows(spans: &[Span], copies: &[(usize, bool)]) -> Vec<Value> {
        spans
            .iter()
            .zip(copies)
            .flat_map(|(span, &(count, upper_case))| {
                (0..count).map(move |copy| row(span, upper_case && copy % 2 == 1))
            })
            .collect()
    }

    fn observe(body: &str) -> (Vec<(TraceId, SpanId, u16)>, Observation) {
        let spans = parse_spans(body).unwrap();
        let mut keys: Vec<(TraceId, SpanId, u16)> = spans
            .iter()
            .map(|s| (s.trace_id.clone(), s.span_id.clone(), s.http_status.code()))
            .collect();
        keys.sort();
        let mut observation = Observation::from_spans(
            &REVISIONS[0].parse().unwrap(),
            &REVISIONS[1].parse().unwrap(),
            &spans,
        );
        observation
            .candidate_failures
            .sort_by(|a, b| (&a.trace_id, &a.span_id).cmp(&(&b.trace_id, &b.span_id)));
        (keys, observation)
    }

    fn conflicting(span: &Span, revision_offset: u8, status_offset: u16) -> Span {
        Span {
            revision: (span.revision + revision_offset) % 3,
            status: 100 + (span.status - 100 + status_offset) % 500,
            ..span.clone()
        }
    }

    fn json_value() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::from),
            any::<i64>().prop_map(Value::from),
            any::<f64>().prop_map(Value::from),
            any::<String>().prop_map(Value::from),
            "[0-9a-fA-F]{16}|[0-9a-fA-F]{32}".prop_map(Value::from),
        ];
        leaf.prop_recursive(4, 32, 6, |inner| {
            prop_oneof![
                proptest::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
                proptest::collection::btree_map(
                    prop_oneof![
                        Just("trace_id".to_owned()),
                        Just("span_id".to_owned()),
                        Just("revision".to_owned()),
                        Just("http_status".to_owned()),
                        any::<String>(),
                    ],
                    inner,
                    0..6,
                )
                .prop_map(|map| Value::Object(map.into_iter().collect())),
            ]
        })
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn sql_literal_is_one_literal_that_reads_back_as_the_value(value in any::<String>()) {
            prop_assert_eq!(
                split_literals(&sql_literal(&value)),
                Some(("?".to_owned(), vec![value]))
            );
        }

        #[test]
        fn the_sql_outside_its_literals_does_not_depend_on_the_arguments(query in span_query()) {
            let (skeleton, literals) = split_literals(&query.sql()).unwrap();
            let (reference, _) = split_literals(&reference_query().sql()).unwrap();
            prop_assert_eq!(skeleton, reference);
            let revision_key = "k8s.pod.label.pod-template-hash";
            let expected = [
                revision_key,
                STATUS_CODE_ATTRIBUTE,
                "SERVER",
                query.route.as_str(),
                "k8s.namespace.name",
                query.namespace.as_str(),
                "k8s.deployment.name",
                query.deployment.as_str(),
                "revgate.run_id",
                query.run_id.as_str(),
                revision_key,
                query.baseline.as_str(),
                query.candidate.as_str(),
            ];
            prop_assert_eq!(literals, expected.map(str::to_owned).to_vec());
        }

        #[test]
        fn parse_spans_never_panics_on_any_text(bytes in proptest::collection::vec(any::<u8>(), 0..300)) {
            let _ = parse_spans(&String::from_utf8_lossy(&bytes));
        }

        #[test]
        fn parse_spans_never_panics_on_any_json(value in json_value()) {
            let _ = parse_spans(&value.to_string());
            let _ = parse_spans(&Value::Array(vec![value]).to_string());
        }

        #[test]
        fn rows_that_share_ids_and_differ_fail_in_every_order(
            (conflict, rows) in spans()
                .prop_filter("no span", |spans| !spans.is_empty())
                .prop_flat_map(|spans| {
                    let offsets = prop_oneof![(1u8..3, Just(0u16)), (Just(0u8), 1u16..500), (1u8..3, 1u16..500)];
                    let copies = proptest::collection::vec((1usize..4, any::<bool>()), spans.len());
                    (Just(spans.clone()), 0..spans.len(), offsets, copies)
                })
                .prop_flat_map(|(spans, pick, (revision_offset, status_offset), copies)| {
                    let conflict = spans[pick].clone();
                    let mut rows = resent_rows(&spans, &copies);
                    rows.push(row(&conflicting(&conflict, revision_offset, status_offset), false));
                    (Just(conflict), Just(rows).prop_shuffle())
                }),
        ) {
            let error = parse_spans(&Value::Array(rows).to_string()).unwrap_err().to_string();
            let (trace_id, span_id) = ids(&conflict);
            prop_assert!(error.contains(&trace_id) && error.contains(&span_id), "{}", error);
        }

        #[test]
        fn resent_and_reordered_rows_give_the_same_spans_and_tallies(
            (spans, resent) in spans().prop_flat_map(|spans| {
                let copies = proptest::collection::vec((1usize..4, any::<bool>()), spans.len());
                (Just(spans.clone()), copies.prop_map(move |copies| resent_rows(&spans, &copies)).prop_shuffle())
            }),
        ) {
            let once: Vec<Value> = spans.iter().map(|s| row(s, false)).collect();
            let (keys, observation) = observe(&Value::Array(once).to_string());
            let (resent_keys, resent_observation) = observe(&Value::Array(resent).to_string());
            prop_assert_eq!(keys.len(), spans.len());
            prop_assert_eq!(resent_keys, keys);
            prop_assert_eq!(resent_observation, observation);
        }

        #[test]
        fn the_revision_sql_outside_its_literals_depends_only_on_the_filters_given(
            query in revision_query(),
        ) {
            let (skeleton, literals) = split_literals(&query.sql()).unwrap();
            let reference = RevisionQuery {
                run_id: query.run_id.as_ref().map(|_| "smoke-42".parse().unwrap()),
                route: query.route.as_ref().map(|_| "GET /checkout".parse().unwrap()),
                ..reference_revision_query()
            };
            let (reference_skeleton, _) = split_literals(&reference.sql()).unwrap();
            prop_assert_eq!(skeleton, reference_skeleton);
            let revision_key = "k8s.pod.label.pod-template-hash";
            let mut expected = vec![
                revision_key,
                STATUS_CODE_ATTRIBUTE,
                "Int64",
                "SERVER",
                "k8s.namespace.name",
                query.namespace.as_str(),
                "k8s.deployment.name",
                query.deployment.as_str(),
                revision_key,
            ];
            if let Some(run_id) = &query.run_id {
                expected.extend(["revgate.run_id", run_id.as_str()]);
            }
            if let Some(route) = &query.route {
                expected.push(route.as_str());
            }
            prop_assert_eq!(literals, expected.into_iter().map(str::to_owned).collect::<Vec<_>>());
        }

        #[test]
        fn parse_timed_spans_never_panics_on_any_json(value in json_value()) {
            let _ = parse_timed_spans(&value.to_string());
            let _ = parse_timed_spans(&Value::Array(vec![value]).to_string());
        }

        #[test]
        fn a_timed_row_is_accepted_only_when_parse_spans_accepts_it(
            value in json_value(),
            start_ns in prop_oneof![Just(Value::Null), any::<i64>().prop_map(Value::from)],
        ) {
            let mut value = value;
            if let Value::Object(map) = &mut value {
                map.insert("start_ns".to_owned(), start_ns);
            }
            let body = Value::Array(vec![value]).to_string();
            if let Ok(timed) = parse_timed_spans(&body) {
                let spans: Vec<ServerSpan> = timed.into_iter().map(|t| t.span).collect();
                prop_assert_eq!(Ok(spans), parse_spans(&body));
            }
        }

        #[test]
        fn resent_and_reordered_timed_rows_give_the_same_spans(
            (spans, resent) in timed_spans().prop_flat_map(|spans| {
                let copies = proptest::collection::vec((1usize..4, any::<bool>()), spans.len());
                (Just(spans.clone()), copies.prop_map(move |copies| resent_timed_rows(&spans, &copies)).prop_shuffle())
            }),
        ) {
            let once: Vec<Value> = spans.iter().map(|s| timed_row(s, false)).collect();
            let parsed = parse_timed_spans(&Value::Array(once).to_string()).unwrap();
            prop_assert_eq!(parsed.len(), spans.len());
            let mut want: Vec<(String, String, i64)> =
                spans.iter().map(|s| { let (t, p) = ids(&s.0); (t, p, s.1) }).collect();
            want.sort();
            let got: Vec<(String, String, i64)> = parsed
                .iter()
                .map(|t| (t.span.trace_id.as_str().to_owned(), t.span.span_id.as_str().to_owned(), t.start_time.unix_nanos()))
                .collect();
            prop_assert_eq!(got, want);
            prop_assert_eq!(parse_timed_spans(&Value::Array(resent).to_string()).unwrap(), parsed);
        }

        #[test]
        fn timed_rows_that_share_ids_and_differ_fail_in_every_order(
            (conflict, rows) in timed_spans()
                .prop_filter("no span", |spans| !spans.is_empty())
                .prop_flat_map(|spans| {
                    let offsets = prop_oneof![
                        (1u8..3, Just(0u16), Just(0i64)),
                        (Just(0u8), 1u16..500, Just(0i64)),
                        (Just(0u8), Just(0u16), prop_oneof![Just(-1i64), Just(1), 2i64..1_000_000_000]),
                    ];
                    let copies = proptest::collection::vec((1usize..4, any::<bool>()), spans.len());
                    (Just(spans.clone()), 0..spans.len(), offsets, copies)
                })
                .prop_flat_map(|(spans, pick, (revision_offset, status_offset, start_offset), copies)| {
                    let (span, start) = spans[pick].clone();
                    let mut rows = resent_timed_rows(&spans, &copies);
                    let other = (conflicting(&span, revision_offset, status_offset), start.wrapping_add(start_offset));
                    rows.push(timed_row(&other, false));
                    (Just(span), Just(rows).prop_shuffle())
                }),
        ) {
            let error = parse_timed_spans(&Value::Array(rows).to_string()).unwrap_err().to_string();
            let (trace_id, span_id) = ids(&conflict);
            prop_assert!(error.contains(&trace_id) && error.contains(&span_id), "{}", error);
        }
    }

    fn revision_query() -> impl Strategy<Value = RevisionQuery> {
        (
            token(),
            token(),
            proptest::option::of(token()),
            proptest::option::of(route()),
        )
            .prop_map(|(namespace, deployment, run_id, route)| RevisionQuery {
                namespace,
                deployment,
                run_id,
                route,
            })
    }

    fn reference_revision_query() -> RevisionQuery {
        RevisionQuery {
            namespace: "demo".parse().unwrap(),
            deployment: "checkout".parse().unwrap(),
            run_id: None,
            route: None,
        }
    }

    #[test]
    fn each_filter_changes_the_revision_sql() {
        let plain = reference_revision_query();
        let with_run = RevisionQuery {
            run_id: Some("smoke-42".parse().unwrap()),
            ..plain.clone()
        };
        let with_route = RevisionQuery {
            route: Some("GET /checkout".parse().unwrap()),
            ..plain.clone()
        };
        let with_both = RevisionQuery {
            route: with_route.route.clone(),
            ..with_run.clone()
        };
        let skeletons: BTreeSet<String> = [plain, with_run, with_route, with_both]
            .iter()
            .map(|q| split_literals(&q.sql()).unwrap().0)
            .collect();
        assert_eq!(skeletons.len(), 4);
    }

    fn timed_spans() -> impl Strategy<Value = Vec<(Span, i64)>> {
        spans().prop_flat_map(|spans| {
            let starts = proptest::collection::vec(prop_oneof![0i64..4, any::<i64>()], spans.len());
            (Just(spans), starts)
                .prop_map(|(spans, starts)| spans.into_iter().zip(starts).collect())
        })
    }

    fn timed_row((span, start): &(Span, i64), upper_case: bool) -> Value {
        let mut row = row(span, upper_case);
        row["start_ns"] = Value::from(*start);
        row
    }

    fn resent_timed_rows(spans: &[(Span, i64)], copies: &[(usize, bool)]) -> Vec<Value> {
        spans
            .iter()
            .zip(copies)
            .flat_map(|(span, &(count, upper_case))| {
                (0..count).map(move |copy| timed_row(span, upper_case && copy % 2 == 1))
            })
            .collect()
    }
}
