//! The boundary to `imbhd`: SQL, `POST /api/query`, and row parsing.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fmt;
use std::num::NonZeroU64;
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use crate::domain::{
    DeploymentName, HttpStatus, Namespace, Observation, Revision, Route, RunId, ServerSpan, SpanId,
    TraceId,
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

fn http_status(attributes: &str) -> Result<HttpStatus, String> {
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
    let status =
        status.ok_or_else(|| format!("{STATUS_CODE_ATTRIBUTE} is not an HTTP status: {value}"))?;
    HttpStatus::try_from(status).map_err(|e| format!("{STATUS_CODE_ATTRIBUTE}: {e}"))
}

fn parse_row(row: Row) -> Result<ServerSpan, String> {
    Ok(ServerSpan {
        trace_id: row.trace_id.parse::<TraceId>()?,
        span_id: row.span_id.parse::<SpanId>()?,
        revision: row.revision.parse::<Revision>()?,
        http_status: http_status(&row.attributes)?,
    })
}

/// Parses a `/api/query` response body into one span per `(trace_id, span_id)`, ordered by
/// those IDs. Rows that repeat a span with the same revision and status give one span. Rows
/// that share the IDs and differ in revision or status are an error.
pub fn parse_spans(body: &str) -> Result<Vec<ServerSpan>, QueryError> {
    let rows: Vec<Row> = serde_json::from_str(body)
        .map_err(|e| QueryError::new(format!("IMBH response is not an array of span rows: {e}")))?;
    let mut spans = BTreeMap::new();
    for (index, row) in rows.into_iter().enumerate() {
        let span = parse_row(row).map_err(|e| QueryError::new(format!("IMBH row {index}: {e}")))?;
        match spans.entry((span.trace_id.clone(), span.span_id.clone())) {
            Entry::Vacant(entry) => {
                entry.insert(span);
            }
            Entry::Occupied(entry) if entry.get() == &span => {}
            Entry::Occupied(entry) => {
                let earlier = entry.get();
                return Err(QueryError::new(format!(
                    "IMBH row {index}: trace_id {} span_id {} has revision {} and status {}, \
                     and an earlier row of the same span has revision {} and status {}",
                    span.trace_id.as_str(),
                    span.span_id.as_str(),
                    span.revision,
                    span.http_status.code(),
                    earlier.revision,
                    earlier.http_status.code(),
                )));
            }
        }
    }
    Ok(spans.into_values().collect())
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
        for status in [0, 99, 600, 700, 65535] {
            let attributes = serde_json::json!({ STATUS_CODE_ATTRIBUTE: status }).to_string();
            let body = Value::Array(vec![row(
                &"a".repeat(32),
                &"1".repeat(16),
                "rev",
                &attributes,
            )])
            .to_string();
            assert!(parse_spans(&body).is_err(), "status {status} was accepted");
        }
    }

    #[test]
    fn a_row_without_a_status_code_is_an_error() {
        let body =
            Value::Array(vec![row(&"a".repeat(32), &"1".repeat(16), "rev", "{}")]).to_string();
        assert!(parse_spans(&body).is_err());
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
    use std::str::FromStr;

    use proptest::prelude::*;
    use proptest::test_runner::Config;

    use super::*;

    fn config() -> Config {
        Config {
            failure_persistence: None,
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

    fn row(span: &Span, upper_case: bool, status_as_text: bool) -> Value {
        let (trace_id, span_id) = ids(span);
        let (trace_id, span_id) = if upper_case {
            (trace_id.to_uppercase(), span_id.to_uppercase())
        } else {
            (trace_id, span_id)
        };
        let status = if status_as_text {
            Value::from(span.status.to_string())
        } else {
            Value::from(span.status)
        };
        serde_json::json!({
            "trace_id": trace_id,
            "span_id": span_id,
            "revision": REVISIONS[usize::from(span.revision)],
            "attributes": serde_json::json!({ STATUS_CODE_ATTRIBUTE: status }).to_string(),
        })
    }

    fn resent_rows(spans: &[Span], copies: &[(usize, bool, bool)]) -> Vec<Value> {
        spans
            .iter()
            .zip(copies)
            .flat_map(|(span, &(count, upper_case, status_as_text))| {
                (0..count).map(move |copy| row(span, upper_case && copy % 2 == 1, status_as_text))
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
                        Just("attributes".to_owned()),
                        Just(STATUS_CODE_ATTRIBUTE.to_owned()),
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
                    let copies = proptest::collection::vec((1usize..4, any::<bool>(), any::<bool>()), spans.len());
                    (Just(spans.clone()), 0..spans.len(), offsets, copies)
                })
                .prop_flat_map(|(spans, pick, (revision_offset, status_offset), copies)| {
                    let conflict = spans[pick].clone();
                    let mut rows = resent_rows(&spans, &copies);
                    rows.push(row(&conflicting(&conflict, revision_offset, status_offset), false, false));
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
                let copies = proptest::collection::vec((1usize..4, any::<bool>(), any::<bool>()), spans.len());
                (Just(spans.clone()), copies.prop_map(move |copies| resent_rows(&spans, &copies)).prop_shuffle())
            }),
        ) {
            let once: Vec<Value> = spans.iter().map(|s| row(s, false, false)).collect();
            let (keys, observation) = observe(&Value::Array(once).to_string());
            let (resent_keys, resent_observation) = observe(&Value::Array(resent).to_string());
            prop_assert_eq!(keys.len(), spans.len());
            prop_assert_eq!(resent_keys, keys);
            prop_assert_eq!(resent_observation, observation);
        }
    }
}
