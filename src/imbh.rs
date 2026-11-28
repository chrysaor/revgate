//! The boundary to `imbhd`: SQL, `POST /api/query`, and row parsing.

use std::collections::HashSet;
use std::fmt;
use std::num::NonZeroU64;
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use crate::domain::{
    DeploymentName, Namespace, Observation, Revision, Route, RunId, ServerSpan, SpanId, TraceId,
};

const STATUS_CODE_ATTRIBUTE: &str = "http.response.status_code";
const BODY_LIMIT: u64 = 256 * 1024 * 1024;
const ERROR_BODY_PREVIEW: usize = 200;
const MAX_CLOSING_RESERVE: Duration = Duration::from_millis(250);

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
            "SELECT hex(trace_id) AS trace_id, hex(span_id) AS span_id, {revision} AS revision, attributes \
             FROM spans \
             WHERE kind = 'SERVER' \
             AND name = {route} \
             AND json_get_str(resource, 'k8s.namespace.name') = {namespace} \
             AND json_get_str(resource, 'k8s.deployment.name') = {deployment} \
             AND json_get_str(attributes, 'revgate.run_id') = {run_id} \
             AND {revision} IN ({baseline}, {candidate})",
            route = sql_literal(self.route.as_str()),
            namespace = sql_literal(self.namespace.as_str()),
            deployment = sql_literal(self.deployment.as_str()),
            run_id = sql_literal(self.run_id.as_str()),
            baseline = sql_literal(self.baseline.as_str()),
            candidate = sql_literal(self.candidate.as_str()),
        )
    }
}

#[derive(Deserialize)]
struct Row {
    trace_id: String,
    span_id: String,
    revision: String,
    attributes: String,
}

fn http_status(attributes: &str) -> Result<u16, String> {
    let attributes: Value =
        serde_json::from_str(attributes).map_err(|e| format!("attributes are not JSON: {e}"))?;
    let value = attributes
        .get(STATUS_CODE_ATTRIBUTE)
        .ok_or_else(|| format!("attributes have no {STATUS_CODE_ATTRIBUTE}"))?;
    let status = match value {
        Value::Number(n) => n.as_u64().and_then(|n| u16::try_from(n).ok()),
        Value::String(s) => s.parse::<u16>().ok(),
        _ => None,
    };
    status.ok_or_else(|| format!("{STATUS_CODE_ATTRIBUTE} is not an HTTP status: {value}"))
}

fn parse_row(row: Row) -> Result<ServerSpan, String> {
    Ok(ServerSpan {
        trace_id: row.trace_id.parse::<TraceId>()?,
        span_id: row.span_id.parse::<SpanId>()?,
        revision: row.revision.parse::<Revision>()?,
        http_status: http_status(&row.attributes)?,
    })
}

/// Parses a `/api/query` response body and keeps the first row of each `(trace_id, span_id)`.
pub fn parse_spans(body: &str) -> Result<Vec<ServerSpan>, QueryError> {
    let rows: Vec<Row> = serde_json::from_str(body)
        .map_err(|e| QueryError::new(format!("IMBH response is not an array of span rows: {e}")))?;
    let mut seen = HashSet::new();
    let mut spans = Vec::new();
    for (index, row) in rows.into_iter().enumerate() {
        let span = parse_row(row).map_err(|e| QueryError::new(format!("IMBH row {index}: {e}")))?;
        if seen.insert((span.trace_id.clone(), span.span_id.clone())) {
            spans.push(span);
        }
    }
    Ok(spans)
}

pub struct Client {
    agent: ureq::Agent,
    endpoint: String,
}

impl Client {
    pub fn new(base_url: &str) -> Self {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            agent,
            endpoint: format!("{}/api/query", base_url.trim_end_matches('/')),
        }
    }

    pub fn fetch(
        &self,
        query: &SpanQuery,
        timeout: Duration,
    ) -> Result<Vec<ServerSpan>, QueryError> {
        let body = serde_json::json!({ "query": query.sql() }).to_string();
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
        parse_spans(&text)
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn row(trace: &str, span: &str, revision: &str, attributes: &str) -> Value {
        serde_json::json!({
            "trace_id": trace, "span_id": span, "revision": revision, "attributes": attributes
        })
    }

    #[test]
    fn status_code_may_be_a_number_or_a_numeric_string() {
        let body = Value::Array(vec![
            row(
                &"A".repeat(32),
                &"1".repeat(16),
                "rev",
                r#"{"http.response.status_code":503}"#,
            ),
            row(
                &"b".repeat(32),
                &"2".repeat(16),
                "rev",
                r#"{"http.response.status_code":"200"}"#,
            ),
        ])
        .to_string();
        let spans = parse_spans(&body).unwrap();
        let got: Vec<(&str, u16)> = spans
            .iter()
            .map(|s| (s.trace_id.as_str(), s.http_status))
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
    fn a_row_without_a_status_code_is_an_error() {
        let body =
            Value::Array(vec![row(&"a".repeat(32), &"1".repeat(16), "rev", "{}")]).to_string();
        assert!(parse_spans(&body).is_err());
    }
}
