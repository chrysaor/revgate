//! The boundary to `imbhd`: SQL, `POST /api/query`, and its JSON array of rows.

use std::time::Duration;

use serde::de::DeserializeOwned;

use crate::diagnosis::ObservedSpans;
use crate::domain::{
    AttributeName, AttributeNames, CountedRequests, DeploymentName, Namespace, Revision,
    RoutedSpan, Routes, TimedSpan,
};
use crate::rows::{self, CountRow, Event, ObservedRow, RouteRow, TimedRow, TraceRow};
use crate::store::{
    self, CaCertificates, DOCTOR_ROW_LIMIT, DoctorQuery, DurationColumn, LiveQuery, QueryError,
    RevisionQuery, SpanQuery, TraceQuery, TraceStore,
};
use crate::trace::TraceSpan;

const STORE: &str = "IMBH";

fn sql_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn revision_column(attributes: &AttributeNames) -> String {
    format!(
        "json_get_str(resource, {})",
        sql_literal(attributes.revision.as_str())
    )
}

fn run_id_column(attributes: &AttributeNames) -> String {
    format!(
        "json_get_str(attributes, {})",
        sql_literal(attributes.run_id.as_str())
    )
}

fn status_column(attributes: &AttributeNames) -> String {
    format!(
        "json_get_num(attributes, {})",
        sql_literal(attributes.status.as_str())
    )
}

impl SpanQuery {
    /// The SQL of this query for `imbhd`.
    pub fn imbh_sql(&self, attributes: &AttributeNames) -> String {
        let revision = revision_column(attributes);
        format!(
            "SELECT hex(trace_id) AS trace_id, hex(span_id) AS span_id, name AS route, \
             {revision} AS revision, {status} AS http_status{duration} \
             FROM spans \
             WHERE kind = 'SERVER' \
             AND name IN ({routes}) \
             AND json_get_str(resource, 'k8s.namespace.name') = {namespace} \
             AND json_get_str(resource, 'k8s.deployment.name') = {deployment} \
             AND {run_id_column} = {run_id} \
             AND {revision} IN ({baseline}, {candidate})",
            status = status_column(attributes),
            duration = match self.durations {
                DurationColumn::Skip => "",
                DurationColumn::Read => ", duration_ns",
            },
            run_id_column = run_id_column(attributes),
            routes = self
                .routes
                .as_slice()
                .iter()
                .map(|route| sql_literal(route.as_str()))
                .collect::<Vec<_>>()
                .join(", "),
            namespace = sql_literal(self.namespace.as_str()),
            deployment = sql_literal(self.deployment.as_str()),
            run_id = sql_literal(self.run_id.as_str()),
            baseline = sql_literal(self.baseline.as_str()),
            candidate = sql_literal(self.candidate.as_str()),
        )
    }
}

/// The histogram of HTTP server requests in the OpenTelemetry semantic conventions. Its
/// count is the number of requests of a series.
pub const REQUEST_METRIC: &str = "http.server.request.duration";

impl SpanQuery {
    /// The SQL that counts the requests of each route, revision, and status from the
    /// cumulative histogram `REQUEST_METRIC` in the window of the run. The window of a revision
    /// runs from the start of its first span of the run to the end of its last one. A series is
    /// one Pod, route, status, and start time. Its requests are its count at its first point at
    /// or after the end of the window, or at its last point while it has none, minus its count
    /// at its last point before the start of the window, or 0 when it has none. A series that
    /// starts after the window, or whose last point is before it, is left out. `settled` is 1
    /// when every series has a point at or after the end of the window.
    pub fn imbh_count_sql(&self, attributes: &AttributeNames) -> String {
        let revision = revision_column(attributes);
        let run = format!(
            "SELECT {revision} AS revision, \
             min(arrow_cast(start_time, 'Int64')) AS window_start, \
             max(arrow_cast(start_time, 'Int64') + duration_ns) AS window_end \
             FROM spans WHERE kind = 'SERVER' AND name IN ({routes}) \
             AND {scope} \
             AND {run_id_column} = {run_id} \
             AND {revisions} \
             GROUP BY {revision}",
            routes = route_list(&self.routes),
            scope = scope(&self.namespace, &self.deployment),
            revisions = revisions(attributes, &self.baseline, &self.candidate),
            run_id_column = run_id_column(attributes),
            run_id = sql_literal(self.run_id.as_str()),
        );
        count_sql(
            attributes,
            &run,
            &self.namespace,
            &self.deployment,
            &self.routes,
            &self.baseline,
            &self.candidate,
        )
    }
}

impl LiveQuery {
    /// The SQL of the failed candidate spans that started in the window, the evidence of
    /// `compare --live`. The requests come from `imbh_count_sql`.
    pub fn imbh_sql(&self, attributes: &AttributeNames) -> String {
        let revision = revision_column(attributes);
        let status = status_column(attributes);
        format!(
            "SELECT hex(trace_id) AS trace_id, hex(span_id) AS span_id, name AS route, \
             {revision} AS revision, {status} AS http_status \
             FROM spans WHERE kind = 'SERVER' AND name IN ({routes}) \
             AND {scope} \
             AND {revision} = {candidate} \
             AND {status} BETWEEN 500 AND 599 \
             AND arrow_cast(start_time, 'Int64') >= {start} \
             AND arrow_cast(start_time, 'Int64') < {end}",
            routes = route_list(&self.routes),
            scope = scope(&self.namespace, &self.deployment),
            candidate = sql_literal(self.candidate.as_str()),
            start = self.window.start().unix_nanos(),
            end = self.window.end().unix_nanos(),
        )
    }

    /// The SQL that counts the requests of each route, revision, and status from the
    /// cumulative histogram `REQUEST_METRIC` in the window of the caller, by the rules of
    /// `SpanQuery::imbh_count_sql` with this window for both revisions.
    pub fn imbh_count_sql(&self, attributes: &AttributeNames) -> String {
        let (start, end) = (
            self.window.start().unix_nanos(),
            self.window.end().unix_nanos(),
        );
        let run = format!(
            "SELECT {baseline} AS revision, \
             arrow_cast({start}, 'Int64') AS window_start, \
             arrow_cast({end}, 'Int64') AS window_end \
             UNION ALL SELECT {candidate}, \
             arrow_cast({start}, 'Int64'), \
             arrow_cast({end}, 'Int64')",
            baseline = sql_literal(self.baseline.as_str()),
            candidate = sql_literal(self.candidate.as_str()),
        );
        count_sql(
            attributes,
            &run,
            &self.namespace,
            &self.deployment,
            &self.routes,
            &self.baseline,
            &self.candidate,
        )
    }
}

fn route_list(routes: &Routes) -> String {
    routes
        .as_slice()
        .iter()
        .map(|route| sql_literal(route.as_str()))
        .collect::<Vec<_>>()
        .join(", ")
}

fn scope(namespace: &Namespace, deployment: &DeploymentName) -> String {
    format!(
        "json_get_str(resource, 'k8s.namespace.name') = {namespace} \
         AND json_get_str(resource, 'k8s.deployment.name') = {deployment}",
        namespace = sql_literal(namespace.as_str()),
        deployment = sql_literal(deployment.as_str()),
    )
}

fn revisions(attributes: &AttributeNames, baseline: &Revision, candidate: &Revision) -> String {
    format!(
        "{revision} IN ({baseline}, {candidate})",
        revision = revision_column(attributes),
        baseline = sql_literal(baseline.as_str()),
        candidate = sql_literal(candidate.as_str()),
    )
}

/// The count of the histogram of `REQUEST_METRIC` in the window of each revision that the
/// `run` subquery selects, with the columns `revision`, `window_start`, and `window_end`.
fn count_sql(
    attributes: &AttributeNames,
    run: &str,
    namespace: &Namespace,
    deployment: &DeploymentName,
    routes: &Routes,
    baseline: &Revision,
    candidate: &Revision,
) -> String {
    format!(
        "WITH run AS ({run}), \
         points AS (SELECT {revision} AS revision, \
         concat(json_get_str(attributes, 'http.request.method'), ' ', json_get_str(attributes, 'http.route')) AS route, \
         {status} AS http_status, resource, attributes, \
         arrow_cast(start_time, 'Int64') AS series_start, arrow_cast(\"time\", 'Int64') AS at, \"count\" AS n \
         FROM metrics_histogram WHERE metric = {metric} AND temporality = 'CUMULATIVE' \
         AND {scope} \
         AND {revisions}), \
         series AS (SELECT p.route, p.revision, p.http_status, \
         coalesce(min(CASE WHEN p.at >= r.window_end THEN p.n END), max(p.n)) \
         - coalesce(max(CASE WHEN p.at < r.window_start THEN p.n END), 0) AS requests, \
         max(CASE WHEN p.at >= r.window_end THEN 1 ELSE 0 END) AS settled \
         FROM points p JOIN run r ON p.revision = r.revision \
         WHERE p.route IN ({routes}) AND p.series_start <= r.window_end \
         GROUP BY p.route, p.revision, p.http_status, p.resource, p.attributes, p.series_start \
         HAVING max(p.at) >= min(r.window_start)) \
         SELECT route, revision, http_status, sum(requests) AS requests, min(settled) AS settled \
         FROM series GROUP BY route, revision, http_status",
        revision = revision_column(attributes),
        status = status_column(attributes),
        metric = sql_literal(REQUEST_METRIC),
        scope = scope(namespace, deployment),
        revisions = revisions(attributes, baseline, candidate),
        routes = route_list(routes),
    )
}

impl RevisionQuery {
    /// The SQL of this query for `imbhd`.
    pub fn imbh_sql(&self, attributes: &AttributeNames) -> String {
        let revision = revision_column(attributes);
        let mut sql = format!(
            "SELECT hex(trace_id) AS trace_id, hex(span_id) AS span_id, {revision} AS revision, \
             {status} AS http_status, \
             arrow_cast(start_time, 'Int64') AS start_ns \
             FROM spans \
             WHERE kind = 'SERVER' \
             AND json_get_str(resource, 'k8s.namespace.name') = {namespace} \
             AND json_get_str(resource, 'k8s.deployment.name') = {deployment} \
             AND {revision} IS NOT NULL",
            status = status_column(attributes),
            namespace = sql_literal(self.namespace.as_str()),
            deployment = sql_literal(self.deployment.as_str()),
        );
        if let Some(run_id) = &self.run_id {
            sql.push_str(&format!(
                " AND {} = {}",
                run_id_column(attributes),
                sql_literal(run_id.as_str())
            ));
        }
        if let Some(route) = &self.route {
            sql.push_str(&format!(" AND name = {}", sql_literal(route.as_str())));
        }
        sql
    }
}

/// One character more than the longest route, so a longer name that `left` cuts still fails
/// the span name check.
const NAME_CHARS: usize = 513;
/// One character more than the longest revision, so a longer hash that `left` cuts still
/// fails the revision check.
const REVISION_CHARS: usize = 64;

impl DoctorQuery {
    /// The SQL of this query for `imbhd`.
    pub fn imbh_sql(&self, attributes: &AttributeNames) -> String {
        let revision = revision_column(attributes);
        let run_id = run_id_column(attributes);
        let status = status_column(attributes);
        let mut sql = format!(
            "SELECT hex(trace_id) AS trace_id, hex(span_id) AS span_id, \
             left(name, {NAME_CHARS}) AS name, \
             left({revision}, {REVISION_CHARS}) AS revision, \
             CASE WHEN {run_id} IS NULL THEN 0 ELSE 1 END AS has_run_id, \
             CASE WHEN abs({status}) < 1e300 THEN {status} END AS http_status \
             FROM spans \
             WHERE kind = 'SERVER' \
             AND json_get_str(resource, 'k8s.namespace.name') = {namespace} \
             AND json_get_str(resource, 'k8s.deployment.name') = {deployment}",
            namespace = sql_literal(self.namespace.as_str()),
            deployment = sql_literal(self.deployment.as_str()),
        );
        if let Some(route) = &self.route {
            sql.push_str(&format!(" AND name = {}", sql_literal(route.as_str())));
        }
        if let Some(wanted) = &self.run_id {
            sql.push_str(&format!(
                " AND ({run_id} IS NULL OR {run_id} = {})",
                sql_literal(wanted.as_str())
            ));
        }
        sql.push_str(&format!(
            " ORDER BY start_time DESC LIMIT {}",
            DOCTOR_ROW_LIMIT + 1
        ));
        sql
    }
}

impl TraceQuery {
    /// The SQL of this query for `imbhd`.
    pub fn imbh_sql(&self, attributes: &AttributeNames) -> String {
        format!(
            "SELECT hex(trace_id) AS trace_id, hex(span_id) AS span_id, \
             hex(parent_span_id) AS parent_span_id, name, kind, service, \
             arrow_cast(start_time, 'Int64') AS start_ns, duration_ns, status_code, status_message, \
             {status} AS http_status, \
             {revision} AS revision, events \
             FROM spans WHERE trace_id = X'{trace_id}'",
            status = status_column(attributes),
            revision = revision_column(attributes),
            trace_id = self.trace_id.as_str(),
        )
    }
}

fn decode_rows<R: DeserializeOwned>(body: &str) -> Result<Vec<R>, QueryError> {
    serde_json::from_str(body)
        .map_err(|e| QueryError::new(format!("IMBH response is not an array of span rows: {e}")))
}

/// Parses a `/api/query` response body of `SpanQuery::imbh_sql` with `rows::spans`.
pub fn parse_spans(
    status: &AttributeName,
    routes: &Routes,
    durations: DurationColumn,
    body: &str,
) -> Result<Vec<RoutedSpan>, QueryError> {
    rows::spans(
        STORE,
        status,
        routes,
        durations,
        decode_rows::<RouteRow>(body)?,
    )
}

/// Parses a `/api/query` response body of `SpanQuery::imbh_count_sql` with `rows::counts`.
pub fn parse_counts(
    status: &AttributeName,
    routes: &Routes,
    body: &str,
) -> Result<Vec<CountedRequests>, QueryError> {
    rows::counts(STORE, status, routes, decode_rows::<CountRow>(body)?)
}

/// Parses a `/api/query` response body of `RevisionQuery::imbh_sql` with `rows::timed_spans`.
pub fn parse_timed_spans(status: &AttributeName, body: &str) -> Result<Vec<TimedSpan>, QueryError> {
    rows::timed_spans(STORE, status, decode_rows::<TimedRow>(body)?)
}

/// Parses a `/api/query` response body of `DoctorQuery::imbh_sql` with `rows::observed_spans`.
pub fn parse_observed_spans(body: &str) -> Result<ObservedSpans, QueryError> {
    rows::observed_spans(STORE, decode_rows::<ObservedRow>(body)?)
}

/// `imbhd` stores the events of a span as the JSON text of an array of objects, and null for
/// a span without events.
fn events(text: Option<String>) -> Result<Vec<Event>, String> {
    text.map_or_else(
        || Ok(Vec::new()),
        |text| {
            serde_json::from_str(&text)
                .map_err(|_| "events is not a JSON array of events".to_owned())
        },
    )
}

/// Parses a `/api/query` response body of `TraceQuery::imbh_sql` with `rows::trace_spans`.
pub fn parse_trace_spans(status: &AttributeName, body: &str) -> Result<Vec<TraceSpan>, QueryError> {
    rows::trace_spans(
        STORE,
        status,
        decode_rows::<TraceRow<Option<String>>>(body)?,
        events,
    )
}

/// The client of one `imbhd`, and the attributes of its spans that hold what revgate reads.
pub struct Client {
    agent: ureq::Agent,
    endpoint: String,
    attributes: AttributeNames,
}

impl Client {
    pub fn new(
        base_url: &str,
        ca_certificates: Option<&CaCertificates>,
        attributes: AttributeNames,
    ) -> Self {
        Self {
            agent: store::agent(ca_certificates),
            endpoint: format!("{}/api/query", base_url.trim_end_matches('/')),
            attributes,
        }
    }

    /// The request counts of `query` from HTTP request metrics, cut off at `timeout`.
    pub fn request_counts(
        &self,
        query: &SpanQuery,
        timeout: Duration,
    ) -> Result<Vec<CountedRequests>, QueryError> {
        let body = self.post(&query.imbh_count_sql(&self.attributes), timeout)?;
        parse_counts(&self.attributes.status, &query.routes, &body)
    }

    /// The failed candidate spans of the window of `query`, cut off at `timeout`.
    pub fn live_spans(
        &self,
        query: &LiveQuery,
        timeout: Duration,
    ) -> Result<Vec<RoutedSpan>, QueryError> {
        let body = self.post(&query.imbh_sql(&self.attributes), timeout)?;
        parse_spans(
            &self.attributes.status,
            &query.routes,
            DurationColumn::Skip,
            &body,
        )
    }

    /// The request counts of the window of `query` from HTTP request metrics, cut off at
    /// `timeout`.
    pub fn live_counts(
        &self,
        query: &LiveQuery,
        timeout: Duration,
    ) -> Result<Vec<CountedRequests>, QueryError> {
        let body = self.post(&query.imbh_count_sql(&self.attributes), timeout)?;
        parse_counts(&self.attributes.status, &query.routes, &body)
    }

    fn post(&self, sql: &str, timeout: Duration) -> Result<String, QueryError> {
        let body = serde_json::json!({ "query": sql }).to_string();
        let request = self
            .agent
            .post(&self.endpoint)
            .content_type("application/json");
        store::send(STORE, &self.endpoint, request, &body, timeout)
    }
}

impl TraceStore for Client {
    fn name(&self) -> &'static str {
        STORE
    }

    fn spans(&self, query: &SpanQuery, timeout: Duration) -> Result<Vec<RoutedSpan>, QueryError> {
        let body = self.post(&query.imbh_sql(&self.attributes), timeout)?;
        parse_spans(
            &self.attributes.status,
            &query.routes,
            query.durations,
            &body,
        )
    }

    fn timed_spans(
        &self,
        query: &RevisionQuery,
        timeout: Duration,
    ) -> Result<Vec<TimedSpan>, QueryError> {
        let body = self.post(&query.imbh_sql(&self.attributes), timeout)?;
        parse_timed_spans(&self.attributes.status, &body)
    }

    fn observed_spans(
        &self,
        query: &DoctorQuery,
        timeout: Duration,
    ) -> Result<ObservedSpans, QueryError> {
        parse_observed_spans(&self.post(&query.imbh_sql(&self.attributes), timeout)?)
    }

    fn trace_spans(
        &self,
        query: &TraceQuery,
        timeout: Duration,
    ) -> Result<Vec<TraceSpan>, QueryError> {
        let body = self.post(&query.imbh_sql(&self.attributes), timeout)?;
        parse_trace_spans(&self.attributes.status, &body)
    }
}

#[cfg(test)]
fn status_attribute() -> AttributeName {
    AttributeNames::default().status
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

    use crate::domain::{Routes, Timestamp};

    fn row(trace: &str, span: &str, revision: &str, http_status: Value) -> Value {
        serde_json::json!({
            "trace_id": trace, "span_id": span, "route": "GET /", "revision": revision,
            "http_status": http_status
        })
    }

    fn parse_spans(status: &AttributeName, body: &str) -> Result<Vec<RoutedSpan>, QueryError> {
        super::parse_spans(
            status,
            &Routes::new(vec!["GET /".parse().unwrap()]).unwrap(),
            DurationColumn::Skip,
            body,
        )
    }

    fn parse_durations(body: &str) -> Result<Vec<Option<u64>>, QueryError> {
        super::parse_spans(
            &status_attribute(),
            &Routes::new(vec!["GET /".parse().unwrap()]).unwrap(),
            DurationColumn::Read,
            body,
        )
        .map(|spans| spans.into_iter().map(|r| r.span.duration_ns).collect())
    }

    fn timed_row(duration_ns: Option<Value>) -> String {
        let mut row = row(&"a".repeat(32), &"1".repeat(16), "rev", Value::from(200.0));
        if let Some(duration_ns) = duration_ns {
            row["duration_ns"] = duration_ns;
        }
        Value::Array(vec![row]).to_string()
    }

    #[test]
    fn a_duration_is_read_only_when_the_query_reads_durations() {
        let body = timed_row(Some(Value::from(5_000_000u64)));
        assert_eq!(parse_durations(&body).unwrap(), [Some(5_000_000)]);
        let spans = parse_spans(&status_attribute(), &body).unwrap();
        assert_eq!(spans[0].span.duration_ns, None);
    }

    #[test]
    fn a_duration_of_2_to_the_63_nanoseconds_or_more_reads_as_0() {
        for (stored, read) in [
            (0, 0),
            ((1u64 << 63) - 1, (1u64 << 63) - 1),
            (1u64 << 63, 0),
            (u64::MAX - 4, 0),
            (u64::MAX, 0),
        ] {
            let body = timed_row(Some(Value::from(stored)));
            assert_eq!(parse_durations(&body).unwrap(), [Some(read)], "{stored}");
        }
    }

    #[test]
    fn a_missing_or_malformed_duration_fails_a_query_that_reads_durations() {
        for duration_ns in [
            None,
            Some(Value::Null),
            Some(Value::from(-5)),
            Some(Value::from(1.5)),
            Some(Value::from("5")),
        ] {
            let body = timed_row(duration_ns.clone());
            let error = parse_durations(&body).unwrap_err().to_string();
            assert!(error.starts_with("IMBH "), "{duration_ns:?}: {error}");
        }
        assert_eq!(
            parse_durations(&timed_row(None)).unwrap_err().to_string(),
            "IMBH row 0: duration_ns is missing"
        );
    }

    #[test]
    fn rows_of_one_span_that_differ_in_duration_are_a_conflict_that_names_both() {
        let row = |duration: u64| {
            let mut row = row(&"a".repeat(32), &"1".repeat(16), "rev", Value::from(200.0));
            row["duration_ns"] = Value::from(duration);
            row
        };
        let body = Value::Array(vec![row(7), row(7), row(9)]).to_string();
        assert_eq!(
            parse_durations(&body).unwrap_err().to_string(),
            format!(
                "IMBH row 2: trace_id {} span_id {} has revision rev, status 200, and duration 9 ns, \
                 and an earlier row of the same span has revision rev, status 200, and duration 7 ns",
                "a".repeat(32),
                "1".repeat(16)
            )
        );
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
        let spans = parse_spans(&status_attribute(), &body).unwrap();
        let got: Vec<(&str, u16)> = spans
            .iter()
            .map(|s| (s.span.trace_id.as_str(), s.span.http_status.code()))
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
    fn a_row_with_a_status_outside_100_to_599_is_an_error() {
        for status in [0.0, 99.0, 600.0, 700.0, 65535.0, 70000.0, -1.0, 1e300] {
            assert!(
                parse_spans(&status_attribute(), &one_row(Value::from(status))).is_err(),
                "status {status} was accepted"
            );
        }
    }

    #[test]
    fn a_status_that_is_not_a_whole_number_is_an_error() {
        for status in [500.5, 99.5, 599.9, 200.000_001] {
            assert!(
                parse_spans(&status_attribute(), &one_row(Value::from(status))).is_err(),
                "status {status} was accepted"
            );
        }
    }

    #[test]
    fn a_row_without_a_status_code_is_an_error() {
        assert!(parse_spans(&status_attribute(), &one_row(Value::Null)).is_err());
        let body = serde_json::json!([{
            "trace_id": "a".repeat(32), "span_id": "1".repeat(16), "route": "GET /", "revision": "rev"
        }]);
        assert!(parse_spans(&status_attribute(), &body.to_string()).is_err());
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
            parse_spans(&status_attribute(), &body)
                .unwrap_err()
                .to_string(),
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
            parse_timed_spans(&status_attribute(), &body)
                .unwrap_err()
                .to_string(),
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
        let spans = parse_timed_spans(
            &status_attribute(),
            &timed_body(Value::from(1_795_920_847_224_467_001i64)),
        )
        .unwrap();
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].span.trace_id.as_str(), "a".repeat(32));
        assert_eq!(spans[0].span.http_status.code(), 503);
        assert_eq!(
            spans[0].start_time,
            Timestamp::from_unix_nanos(1_795_920_847_224_467_001)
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
                parse_timed_spans(&status_attribute(), &timed_body(start_ns.clone())).is_err(),
                "{start_ns}"
            );
        }
        assert!(parse_timed_spans(&status_attribute(), &one_row(Value::from(200.0))).is_err());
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
                parse_timed_spans(&status_attribute(), &Value::Array(vec![row]).to_string())
                    .is_err(),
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

    use crate::domain::{
        LiveWindow, Route, RouteObservation, Routes, ServerSpan, SpanId, Timestamp, TraceId,
    };

    fn config() -> Config {
        Config {
            failure_persistence: None,
            max_shrink_iters: 128,
            ..Config::default()
        }
    }

    pub(super) fn split_literals(sql: &str) -> Option<(String, Vec<String>)> {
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

    pub(super) fn token<T: FromStr<Err = String> + std::fmt::Debug>() -> impl Strategy<Value = T> {
        "[A-Za-z0-9._-]{1,63}".prop_map(|s| s.parse().unwrap())
    }

    pub(super) fn attribute_names() -> impl Strategy<Value = AttributeNames> {
        let name = || "[A-Za-z0-9./_-]{1,40}".prop_map(|s| s.parse::<AttributeName>().unwrap());
        (name(), name(), name()).prop_map(|(revision, run_id, status)| AttributeNames {
            revision,
            run_id,
            status,
        })
    }

    pub(super) fn route() -> impl Strategy<Value = Route> {
        prop_oneof![any::<String>(), "[ -~]{1,40}", "('|[a-z /]){1,20}"]
            .prop_filter_map("not a route", |s| s.parse().ok())
    }

    pub(super) fn routes() -> impl Strategy<Value = Routes> {
        proptest::collection::vec(route(), 1..5)
            .prop_filter_map("a route given twice", |routes| Routes::new(routes).ok())
    }

    fn durations() -> impl Strategy<Value = DurationColumn> {
        prop_oneof![Just(DurationColumn::Skip), Just(DurationColumn::Read)]
    }

    fn span_query() -> impl Strategy<Value = SpanQuery> {
        (
            (token(), token(), token(), routes(), token(), token()),
            durations(),
        )
            .prop_map(
                |((namespace, deployment, run_id, routes, baseline, candidate), durations)| {
                    SpanQuery {
                        namespace,
                        deployment,
                        run_id,
                        routes,
                        baseline,
                        candidate,
                        durations,
                    }
                },
            )
    }

    fn reference_query(routes: usize, durations: DurationColumn) -> SpanQuery {
        SpanQuery {
            namespace: "demo".parse().unwrap(),
            deployment: "checkout".parse().unwrap(),
            run_id: "smoke-42".parse().unwrap(),
            routes: Routes::new(
                (0..routes)
                    .map(|i| format!("GET /{i}").parse().unwrap())
                    .collect(),
            )
            .unwrap(),
            baseline: "aaaaaaaaaa".parse().unwrap(),
            candidate: "bbbbbbbbbb".parse().unwrap(),
            durations,
        }
    }

    #[test]
    fn the_compare_sql_selects_the_duration_only_when_the_query_reads_durations() {
        let sql = |durations| reference_query(1, durations).imbh_sql(&AttributeNames::default());
        let without = sql(DurationColumn::Skip);
        assert_eq!(
            without,
            "SELECT hex(trace_id) AS trace_id, hex(span_id) AS span_id, name AS route, \
             json_get_str(resource, 'k8s.pod.label.pod-template-hash') AS revision, \
             json_get_num(attributes, 'http.response.status_code') AS http_status \
             FROM spans WHERE kind = 'SERVER' AND name IN ('GET /0') \
             AND json_get_str(resource, 'k8s.namespace.name') = 'demo' \
             AND json_get_str(resource, 'k8s.deployment.name') = 'checkout' \
             AND json_get_str(attributes, 'revgate.run_id') = 'smoke-42' \
             AND json_get_str(resource, 'k8s.pod.label.pod-template-hash') IN ('aaaaaaaaaa', 'bbbbbbbbbb')"
        );
        assert_eq!(
            sql(DurationColumn::Read),
            without.replace(
                " AS http_status FROM spans ",
                " AS http_status, duration_ns FROM spans "
            )
        );
    }

    #[test]
    fn the_count_sql_takes_the_window_from_the_spans_of_the_run_and_counts_the_histogram() {
        assert_eq!(
            reference_query(2, DurationColumn::Read).imbh_count_sql(&AttributeNames::default()),
            "WITH run AS (SELECT json_get_str(resource, 'k8s.pod.label.pod-template-hash') AS revision, \
             min(arrow_cast(start_time, 'Int64')) AS window_start, \
             max(arrow_cast(start_time, 'Int64') + duration_ns) AS window_end \
             FROM spans WHERE kind = 'SERVER' AND name IN ('GET /0', 'GET /1') \
             AND json_get_str(resource, 'k8s.namespace.name') = 'demo' \
             AND json_get_str(resource, 'k8s.deployment.name') = 'checkout' \
             AND json_get_str(attributes, 'revgate.run_id') = 'smoke-42' \
             AND json_get_str(resource, 'k8s.pod.label.pod-template-hash') IN ('aaaaaaaaaa', 'bbbbbbbbbb') \
             GROUP BY json_get_str(resource, 'k8s.pod.label.pod-template-hash')), \
             points AS (SELECT json_get_str(resource, 'k8s.pod.label.pod-template-hash') AS revision, \
             concat(json_get_str(attributes, 'http.request.method'), ' ', json_get_str(attributes, 'http.route')) AS route, \
             json_get_num(attributes, 'http.response.status_code') AS http_status, resource, attributes, \
             arrow_cast(start_time, 'Int64') AS series_start, arrow_cast(\"time\", 'Int64') AS at, \"count\" AS n \
             FROM metrics_histogram WHERE metric = 'http.server.request.duration' AND temporality = 'CUMULATIVE' \
             AND json_get_str(resource, 'k8s.namespace.name') = 'demo' \
             AND json_get_str(resource, 'k8s.deployment.name') = 'checkout' \
             AND json_get_str(resource, 'k8s.pod.label.pod-template-hash') IN ('aaaaaaaaaa', 'bbbbbbbbbb')), \
             series AS (SELECT p.route, p.revision, p.http_status, \
             coalesce(min(CASE WHEN p.at >= r.window_end THEN p.n END), max(p.n)) \
             - coalesce(max(CASE WHEN p.at < r.window_start THEN p.n END), 0) AS requests, \
             max(CASE WHEN p.at >= r.window_end THEN 1 ELSE 0 END) AS settled \
             FROM points p JOIN run r ON p.revision = r.revision \
             WHERE p.route IN ('GET /0', 'GET /1') AND p.series_start <= r.window_end \
             GROUP BY p.route, p.revision, p.http_status, p.resource, p.attributes, p.series_start \
             HAVING max(p.at) >= min(r.window_start)) \
             SELECT route, revision, http_status, sum(requests) AS requests, min(settled) AS settled \
             FROM series GROUP BY route, revision, http_status"
        );
    }

    fn reference_live_query(routes: usize) -> LiveQuery {
        let SpanQuery {
            namespace,
            deployment,
            routes,
            baseline,
            candidate,
            ..
        } = reference_query(routes, DurationColumn::Skip);
        LiveQuery {
            namespace,
            deployment,
            routes,
            baseline,
            candidate,
            window: LiveWindow::ending(
                Timestamp::from_unix_nanos(1_800_000_600_000_000_000),
                600_000_000_000,
            )
            .unwrap(),
        }
    }

    #[test]
    fn the_live_sql_selects_the_failed_candidate_spans_of_the_window() {
        assert_eq!(
            reference_live_query(2).imbh_sql(&AttributeNames::default()),
            "SELECT hex(trace_id) AS trace_id, hex(span_id) AS span_id, name AS route, \
             json_get_str(resource, 'k8s.pod.label.pod-template-hash') AS revision, \
             json_get_num(attributes, 'http.response.status_code') AS http_status \
             FROM spans WHERE kind = 'SERVER' AND name IN ('GET /0', 'GET /1') \
             AND json_get_str(resource, 'k8s.namespace.name') = 'demo' \
             AND json_get_str(resource, 'k8s.deployment.name') = 'checkout' \
             AND json_get_str(resource, 'k8s.pod.label.pod-template-hash') = 'bbbbbbbbbb' \
             AND json_get_num(attributes, 'http.response.status_code') BETWEEN 500 AND 599 \
             AND arrow_cast(start_time, 'Int64') >= 1800000000000000000 \
             AND arrow_cast(start_time, 'Int64') < 1800000600000000000"
        );
    }

    #[test]
    fn the_live_count_sql_counts_the_histogram_in_the_window_of_the_caller() {
        let run =
            reference_query(2, DurationColumn::Skip).imbh_count_sql(&AttributeNames::default());
        let (_, counts) = run.split_once(" points AS ").unwrap();
        assert_eq!(
            reference_live_query(2).imbh_count_sql(&AttributeNames::default()),
            format!(
                "WITH run AS (SELECT 'aaaaaaaaaa' AS revision, \
                 arrow_cast(1800000000000000000, 'Int64') AS window_start, \
                 arrow_cast(1800000600000000000, 'Int64') AS window_end \
                 UNION ALL SELECT 'bbbbbbbbbb', \
                 arrow_cast(1800000000000000000, 'Int64'), \
                 arrow_cast(1800000600000000000, 'Int64')), points AS {counts}"
            )
        );
    }

    #[test]
    fn a_window_before_1970_is_written_as_a_negative_number() {
        let mut query = reference_live_query(1);
        query.window = LiveWindow::ending(Timestamp::from_unix_nanos(5), 7).unwrap();
        let sql = query.imbh_count_sql(&AttributeNames::default());
        assert!(
            sql.contains(
                "arrow_cast(-2, 'Int64') AS window_start, arrow_cast(5, 'Int64') AS window_end"
            ),
            "{sql}"
        );
    }

    /// The routes of the rows of `Span`: a plain one, and one with a quote, a backslash, and
    /// the text that ClickHouse reads as null.
    const ROUTES: [&str; 2] = ["GET /a", "GET /o'b\\N"];

    fn span_routes() -> Routes {
        Routes::new(ROUTES.iter().map(|r| r.parse().unwrap()).collect()).unwrap()
    }

    pub(super) fn parse_routed(body: &str) -> Result<Vec<RoutedSpan>, QueryError> {
        parse_spans(
            &status_attribute(),
            &span_routes(),
            DurationColumn::Skip,
            body,
        )
    }

    pub(super) fn parse_counted(body: &str) -> Result<Vec<CountedRequests>, QueryError> {
        parse_counts(&status_attribute(), &span_routes(), body)
    }

    #[test]
    fn a_count_row_reads_its_requests_as_a_number_or_as_a_numeric_text() {
        let body = serde_json::json!([
            {"route": "GET /a", "revision": "base", "http_status": 200.0, "requests": "100", "settled": 1},
            {"route": "GET /o'b\\N", "revision": "cand", "http_status": 503.0, "requests": 7, "settled": 0},
        ])
        .to_string();
        assert_eq!(
            parse_counted(&body).unwrap(),
            [
                CountedRequests {
                    route: "GET /a".parse().unwrap(),
                    revision: "base".parse().unwrap(),
                    http_status: 200.try_into().unwrap(),
                    requests: 100,
                    settled: true,
                },
                CountedRequests {
                    route: "GET /o'b\\N".parse().unwrap(),
                    revision: "cand".parse().unwrap(),
                    http_status: 503.try_into().unwrap(),
                    requests: 7,
                    settled: false,
                },
            ]
        );
    }

    #[test]
    fn a_count_row_that_cannot_be_counted_is_an_error_that_names_the_row() {
        let error = |row: Value| {
            let good = serde_json::json!(
                {"route": "GET /a", "revision": "base", "http_status": 200.0, "requests": 1, "settled": 1}
            );
            let mut bad = good.clone();
            for (key, value) in row.as_object().unwrap() {
                bad[key] = value.clone();
            }
            parse_counted(&Value::Array(vec![good, bad]).to_string())
                .err()
                .map(|e| e.to_string())
        };
        for (row, message) in [
            (
                serde_json::json!({"requests": "-3"}),
                "IMBH row 1: requests is not a whole number at or above 0",
            ),
            (
                serde_json::json!({"requests": -3}),
                "IMBH row 1: requests is not a whole number at or above 0",
            ),
            (
                serde_json::json!({"requests": 1.5}),
                "IMBH row 1: requests is not a whole number at or above 0",
            ),
            (
                serde_json::json!({"requests": null}),
                "IMBH row 1: requests is not a whole number at or above 0",
            ),
            (
                serde_json::json!({"route": "GET /b"}),
                "IMBH row 1: route is not one of the --route values",
            ),
            (
                serde_json::json!({"http_status": null}),
                "IMBH row 1: http.response.status_code is missing, or is neither a number nor a numeric string",
            ),
            (serde_json::json!({"revision": ""}), "IMBH row 1: "),
        ] {
            let found = error(row.clone()).unwrap_or_default();
            assert!(found.starts_with(message), "{row}: {found}");
        }
    }

    pub(super) fn parse_plain(body: &str) -> Result<Vec<ServerSpan>, QueryError> {
        parse_routed(body).map(|routed| routed.into_iter().map(|r| r.span).collect())
    }

    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
    struct Span {
        trace: u8,
        span: u8,
        route: u8,
        revision: u8,
        status: u16,
    }

    const REVISIONS: [&str; 3] = ["base", "cand", "other"];

    fn spans() -> impl Strategy<Value = Vec<Span>> {
        proptest::collection::btree_map((0u8..8, 0u8..4), (0u8..2, 0u8..3, 100u16..600), 0..24)
            .prop_map(|spans| {
                spans
                    .into_iter()
                    .map(|((trace, span), (route, revision, status))| Span {
                        trace,
                        span,
                        route,
                        revision,
                        status,
                    })
                    .collect()
            })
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
            "route": ROUTES[usize::from(span.route)],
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

    type Key = (TraceId, SpanId, String, u16);

    fn observe(body: &str) -> (Vec<Key>, Vec<RouteObservation>) {
        let spans = parse_routed(body).unwrap();
        let mut keys: Vec<Key> = spans
            .iter()
            .map(|s| {
                (
                    s.span.trace_id.clone(),
                    s.span.span_id.clone(),
                    s.route.as_str().to_owned(),
                    s.span.http_status.code(),
                )
            })
            .collect();
        keys.sort();
        let mut observations = RouteObservation::of_routes(
            &span_routes(),
            &REVISIONS[0].parse().unwrap(),
            &REVISIONS[1].parse().unwrap(),
            &spans,
        );
        for routed in &mut observations {
            routed
                .observation
                .candidate_failures
                .sort_by(|a, b| (&a.trace_id, &a.span_id).cmp(&(&b.trace_id, &b.span_id)));
        }
        (keys, observations)
    }

    fn conflicting(span: &Span, (route, revision, status): (u8, u8, u16)) -> Span {
        Span {
            route: (span.route + route) % 2,
            revision: (span.revision + revision) % 3,
            status: 100 + (span.status - 100 + status) % 500,
            ..span.clone()
        }
    }

    pub(super) fn json_value() -> impl Strategy<Value = Value> {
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
                        Just("route".to_owned()),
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

    pub(super) fn near_row() -> impl Strategy<Value = Value> {
        fn field(valid: BoxedStrategy<Value>) -> impl Strategy<Value = Option<Value>> {
            prop_oneof![
                6 => valid.prop_map(Some),
                1 => prop_oneof![
                    Just(Value::Null),
                    any::<i64>().prop_map(Value::from),
                    "[ -~]{0,8}".prop_map(Value::from),
                    Just(Value::from(500.5)),
                    Just(Value::Array(Vec::new())),
                ]
                .prop_map(Some),
                1 => Just(None),
            ]
        }
        (
            field("[0-9a-fA-F]{32}".prop_map(Value::from).boxed()),
            field("[0-9a-fA-F]{16}".prop_map(Value::from).boxed()),
            field(
                prop_oneof![
                    proptest::sample::select(ROUTES.to_vec()).prop_map(Value::from),
                    "GET /[a-c]|get /a|GET /a ".prop_map(Value::from),
                ]
                .boxed(),
            ),
            field("[A-Za-z0-9._-]{1,12}".prop_map(Value::from).boxed()),
            field(
                prop_oneof![
                    100u16..600,
                    proptest::sample::select(vec![99u16, 100, 599, 600]),
                ]
                .prop_map(|status| Value::from(f64::from(status)))
                .boxed(),
            ),
        )
            .prop_map(|(trace_id, span_id, route, revision, http_status)| {
                let fields = [
                    ("trace_id", trace_id),
                    ("span_id", span_id),
                    ("route", route),
                    ("revision", revision),
                    ("http_status", http_status),
                ];
                Value::Object(
                    fields
                        .into_iter()
                        .filter_map(|(key, value)| Some((key.to_owned(), value?)))
                        .collect(),
                )
            })
    }

    pub(super) fn any_row() -> impl Strategy<Value = Value> {
        prop_oneof![json_value(), near_row()]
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
        fn the_sql_outside_its_literals_does_not_depend_on_the_arguments(
            query in span_query(),
            names in attribute_names(),
        ) {
            let (skeleton, literals) = split_literals(&query.imbh_sql(&names)).unwrap();
            let routes = query.routes.as_slice();
            let (reference, _) = split_literals(
                &reference_query(routes.len(), query.durations).imbh_sql(&AttributeNames::default()),
            )
            .unwrap();
            prop_assert_eq!(skeleton, reference);
            let revision_key = names.revision.as_str();
            let mut expected = vec![revision_key, names.status.as_str(), "SERVER"];
            expected.extend(routes.iter().map(Route::as_str));
            expected.extend([
                "k8s.namespace.name",
                query.namespace.as_str(),
                "k8s.deployment.name",
                query.deployment.as_str(),
                names.run_id.as_str(),
                query.run_id.as_str(),
                revision_key,
                query.baseline.as_str(),
                query.candidate.as_str(),
            ]);
            prop_assert_eq!(literals, expected.into_iter().map(str::to_owned).collect::<Vec<_>>());
        }

        #[test]
        fn the_live_sql_outside_its_literals_and_window_does_not_depend_on_the_arguments(
            query in span_query(),
            names in attribute_names(),
        ) {
            let window = reference_live_query(1).window;
            let SpanQuery { namespace, deployment, routes, baseline, candidate, .. } = query;
            let live = LiveQuery { namespace, deployment, routes, baseline, candidate, window };
            let reference = reference_live_query(live.routes.as_slice().len());
            for (sql, reference_sql) in [
                (live.imbh_sql(&names), reference.imbh_sql(&AttributeNames::default())),
                (live.imbh_count_sql(&names), reference.imbh_count_sql(&AttributeNames::default())),
            ] {
                let (skeleton, literals) = split_literals(&sql).unwrap();
                let (expected, _) = split_literals(&reference_sql).unwrap();
                prop_assert_eq!(skeleton, expected);
                prop_assert!(literals.iter().all(|l| !l.contains("smoke-42")));
            }
            let (_, literals) = split_literals(&live.imbh_sql(&names)).unwrap();
            let mut expected = vec![names.revision.as_str(), names.status.as_str(), "SERVER"];
            expected.extend(live.routes.as_slice().iter().map(Route::as_str));
            expected.extend([
                "k8s.namespace.name",
                live.namespace.as_str(),
                "k8s.deployment.name",
                live.deployment.as_str(),
                names.revision.as_str(),
                live.candidate.as_str(),
                names.status.as_str(),
                "Int64",
                "Int64",
            ]);
            prop_assert_eq!(literals, expected.into_iter().map(str::to_owned).collect::<Vec<_>>());
        }

        #[test]
        fn the_count_sql_outside_its_literals_does_not_depend_on_the_arguments(
            query in span_query(),
            names in attribute_names(),
        ) {
            let (skeleton, literals) = split_literals(&query.imbh_count_sql(&names)).unwrap();
            let routes: Vec<&str> = query.routes.as_slice().iter().map(Route::as_str).collect();
            let (reference, _) = split_literals(
                &reference_query(routes.len(), query.durations).imbh_count_sql(&AttributeNames::default()),
            )
            .unwrap();
            prop_assert_eq!(skeleton, reference);
            let revision = names.revision.as_str();
            let int64 = "Int64";
            let scope = [
                "k8s.namespace.name",
                query.namespace.as_str(),
                "k8s.deployment.name",
                query.deployment.as_str(),
            ];
            let mut expected = vec![revision, int64, int64, "SERVER"];
            expected.extend(&routes);
            expected.extend(scope);
            expected.extend([names.run_id.as_str(), query.run_id.as_str()]);
            expected.extend([revision, query.baseline.as_str(), query.candidate.as_str(), revision]);
            expected.extend([revision, "http.request.method", " ", "http.route", names.status.as_str()]);
            expected.extend([int64, int64, "http.server.request.duration", "CUMULATIVE"]);
            expected.extend(scope);
            expected.extend([revision, query.baseline.as_str(), query.candidate.as_str()]);
            expected.extend(&routes);
            prop_assert_eq!(literals, expected.into_iter().map(str::to_owned).collect::<Vec<_>>());
        }

        #[test]
        fn parse_counts_never_panics_on_any_json(value in any_row()) {
            let _ = parse_counted(&value.to_string());
            let _ = parse_counted(&Value::Array(vec![value]).to_string());
        }

        #[test]
        fn parse_spans_never_panics_on_any_text(bytes in proptest::collection::vec(any::<u8>(), 0..300)) {
            let _ = parse_routed(&String::from_utf8_lossy(&bytes));
        }

        #[test]
        fn parse_spans_never_panics_on_any_json(value in any_row()) {
            let _ = parse_routed(&value.to_string());
            let _ = parse_routed(&Value::Array(vec![value]).to_string());
        }

        #[test]
        fn rows_that_share_ids_and_differ_fail_in_every_order(
            (conflict, rows) in spans()
                .prop_filter("no span", |spans| !spans.is_empty())
                .prop_flat_map(|spans| {
                    let offsets = prop_oneof![
                        (Just(1u8), Just(0u8), Just(0u16)),
                        (Just(0u8), 1u8..3, Just(0u16)),
                        (Just(0u8), Just(0u8), 1u16..500),
                        (0u8..2, 1u8..3, 1u16..500),
                    ];
                    let copies = proptest::collection::vec((1usize..4, any::<bool>()), spans.len());
                    (Just(spans.clone()), 0..spans.len(), offsets, copies)
                })
                .prop_flat_map(|(spans, pick, offsets, copies)| {
                    let conflict = spans[pick].clone();
                    let mut rows = resent_rows(&spans, &copies);
                    rows.push(row(&conflicting(&conflict, offsets), false));
                    (Just(conflict), Just(rows).prop_shuffle())
                }),
        ) {
            let error = parse_routed(&Value::Array(rows).to_string()).unwrap_err().to_string();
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
            names in attribute_names(),
        ) {
            let (skeleton, literals) = split_literals(&query.imbh_sql(&names)).unwrap();
            let reference = RevisionQuery {
                run_id: query.run_id.as_ref().map(|_| "smoke-42".parse().unwrap()),
                route: query.route.as_ref().map(|_| "GET /checkout".parse().unwrap()),
                ..reference_revision_query()
            };
            let (reference_skeleton, _) =
                split_literals(&reference.imbh_sql(&AttributeNames::default())).unwrap();
            prop_assert_eq!(skeleton, reference_skeleton);
            let revision_key = names.revision.as_str();
            let mut expected = vec![
                revision_key,
                names.status.as_str(),
                "Int64",
                "SERVER",
                "k8s.namespace.name",
                query.namespace.as_str(),
                "k8s.deployment.name",
                query.deployment.as_str(),
                revision_key,
            ];
            if let Some(run_id) = &query.run_id {
                expected.extend([names.run_id.as_str(), run_id.as_str()]);
            }
            if let Some(route) = &query.route {
                expected.push(route.as_str());
            }
            prop_assert_eq!(literals, expected.into_iter().map(str::to_owned).collect::<Vec<_>>());
        }

        #[test]
        fn parse_timed_spans_never_panics_on_any_json(value in any_row()) {
            let _ = parse_timed_spans(&status_attribute(), &value.to_string());
            let _ = parse_timed_spans(&status_attribute(), &Value::Array(vec![value]).to_string());
        }

        #[test]
        fn a_timed_row_is_accepted_exactly_when_parse_spans_accepts_it_and_its_start_time_is_whole(
            row in near_row(),
            start_ns in prop_oneof![
                4 => any::<i64>().prop_map(Value::from),
                1 => Just(Value::Null),
                1 => Just(Value::from(1.5)),
                1 => "[0-9]{1,19}".prop_map(Value::from),
            ],
        ) {
            let whole = start_ns.is_i64();
            let mut row = row;
            row["start_ns"] = start_ns;
            row["route"] = Value::from(ROUTES[0]);
            let body = Value::Array(vec![row]).to_string();
            let plain = parse_plain(&body);
            match parse_timed_spans(&status_attribute(), &body) {
                Ok(timed) => {
                    prop_assert!(whole, "{}", body);
                    let spans: Vec<ServerSpan> = timed.into_iter().map(|t| t.span).collect();
                    prop_assert_eq!(Ok(spans), plain);
                }
                Err(_) => prop_assert!(plain.is_err() || !whole, "{}", body),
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
            let parsed = parse_timed_spans(&status_attribute(), &Value::Array(once).to_string()).unwrap();
            prop_assert_eq!(parsed.len(), spans.len());
            let mut want: Vec<(String, String, i64)> =
                spans.iter().map(|s| { let (t, p) = ids(&s.0); (t, p, s.1) }).collect();
            want.sort();
            let got: Vec<(String, String, i64)> = parsed
                .iter()
                .map(|t| (t.span.trace_id.as_str().to_owned(), t.span.span_id.as_str().to_owned(), t.start_time.unix_nanos()))
                .collect();
            prop_assert_eq!(got, want);
            prop_assert_eq!(parse_timed_spans(&status_attribute(), &Value::Array(resent).to_string()).unwrap(), parsed);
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
                    let other = (conflicting(&span, (0, revision_offset, status_offset)), start.wrapping_add(start_offset));
                    rows.push(timed_row(&other, false));
                    (Just(span), Just(rows).prop_shuffle())
                }),
        ) {
            let error = parse_timed_spans(&status_attribute(), &Value::Array(rows).to_string()).unwrap_err().to_string();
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
            .map(|q| {
                split_literals(&q.imbh_sql(&AttributeNames::default()))
                    .unwrap()
                    .0
            })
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

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod doctor_tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::diagnosis::ObservedSpan;
    use crate::domain::{HttpStatus, TraceId};

    fn row(trace: &str, span: &str) -> Value {
        json!({
            "trace_id": trace,
            "span_id": span,
            "name": "GET /checkout",
            "revision": "aaaaaaaaaa",
            "has_run_id": 1,
            "http_status": 503.0,
        })
    }

    fn one(change: impl Fn(&mut Value)) -> Result<ObservedSpans, QueryError> {
        let mut row = row(&"A".repeat(32), &"1".repeat(16));
        change(&mut row);
        parse_observed_spans(&Value::Array(vec![row]).to_string())
    }

    fn only(change: impl Fn(&mut Value)) -> ObservedSpan {
        let observed = one(change).unwrap();
        assert_eq!(observed.spans.len(), 1);
        observed.spans[0].clone()
    }

    #[test]
    fn a_full_row_keeps_every_value() {
        assert_eq!(
            one(|_| {}).unwrap(),
            ObservedSpans {
                spans: vec![ObservedSpan {
                    trace_id: "a".repeat(32).parse().unwrap(),
                    span_id: "1".repeat(16).parse().unwrap(),
                    name: "GET /checkout".to_owned(),
                    revision: Some("aaaaaaaaaa".parse().unwrap()),
                    has_run_id: true,
                    http_status: Some(HttpStatus::try_from(503).unwrap()),
                }],
                truncated: false,
            }
        );
    }

    #[test]
    fn a_missing_or_malformed_revision_is_no_revision() {
        for revision in [
            json!(null),
            json!("a/b c"),
            json!(""),
            json!("h".repeat(64)),
        ] {
            assert_eq!(
                only(|r| r["revision"] = revision.clone()).revision,
                None,
                "{revision}"
            );
        }
        assert!(
            only(|r| r["revision"] = json!("h".repeat(63)))
                .revision
                .is_some()
        );
    }

    #[test]
    fn a_status_that_compare_rejects_is_no_status() {
        for status in [
            json!(null),
            json!(500.5),
            json!(99.0),
            json!(700.0),
            json!(-1.0),
        ] {
            assert_eq!(
                only(|r| r["http_status"] = status.clone()).http_status,
                None,
                "{status}"
            );
        }
        assert_eq!(
            only(|r| r["http_status"] = json!(200.0)).http_status,
            Some(HttpStatus::try_from(200).unwrap())
        );
    }

    #[test]
    fn the_run_id_flag_is_0_or_1() {
        assert!(!only(|r| r["has_run_id"] = json!(0)).has_run_id);
        assert!(only(|r| r["has_run_id"] = json!(1)).has_run_id);
        for flag in [json!(2), json!(-1), json!("true"), json!(null)] {
            assert!(one(|r| r["has_run_id"] = flag.clone()).is_err(), "{flag}");
        }
    }

    #[test]
    fn a_row_without_ids_or_a_name_is_an_error() {
        assert!(one(|r| r["trace_id"] = json!("xyz")).is_err());
        assert!(one(|r| r["span_id"] = json!(null)).is_err());
        assert!(one(|r| r["name"] = json!(null)).is_err());
        assert!(
            one(|r| {
                r.as_object_mut().unwrap().remove("http_status");
            })
            .is_ok()
        );
    }

    #[test]
    fn resent_rows_give_one_span_and_rows_that_differ_fail() {
        let resent = Value::Array(vec![
            row(&"a".repeat(32), &"1".repeat(16)),
            row(&"A".repeat(32), &"1".repeat(16)),
        ]);
        assert_eq!(
            parse_observed_spans(&resent.to_string())
                .unwrap()
                .spans
                .len(),
            1
        );
        let mut other = row(&"a".repeat(32), &"1".repeat(16));
        other["http_status"] = json!(null);
        other["has_run_id"] = json!(0);
        other["revision"] = json!(null);
        other["name"] = json!("GET");
        let conflict = Value::Array(vec![row(&"a".repeat(32), &"1".repeat(16)), other]);
        assert_eq!(
            parse_observed_spans(&conflict.to_string())
                .unwrap_err()
                .to_string(),
            format!(
                "IMBH row 1: trace_id {} span_id {} has revision none, no run ID, status none, \
                 and name \"GET\", and an earlier row of the same span has revision aaaaaaaaaa, \
                 a run ID, status 503, and name \"GET /checkout\"",
                "a".repeat(32),
                "1".repeat(16)
            )
        );
    }

    fn rows(count: usize) -> String {
        Value::Array(
            (0..count)
                .map(|i| row(&format!("{i:032x}"), &"1".repeat(16)))
                .collect(),
        )
        .to_string()
    }

    #[test]
    fn rows_past_the_limit_are_dropped_and_mark_the_result_truncated() {
        let at_limit = parse_observed_spans(&rows(DOCTOR_ROW_LIMIT)).unwrap();
        assert_eq!(at_limit.spans.len(), DOCTOR_ROW_LIMIT);
        assert!(!at_limit.truncated);
        let over = parse_observed_spans(&rows(DOCTOR_ROW_LIMIT + 1)).unwrap();
        assert!(over.truncated);
        assert_eq!(over.spans.len(), DOCTOR_ROW_LIMIT);
        let last: TraceId = format!("{DOCTOR_ROW_LIMIT:032x}").parse().unwrap();
        assert!(over.spans.iter().all(|s| s.trace_id != last));
    }

    #[test]
    fn the_sql_reads_the_latest_rows_and_one_more_than_the_limit() {
        let query = DoctorQuery {
            namespace: "demo".parse().unwrap(),
            deployment: "checkout".parse().unwrap(),
            run_id: Some("smoke-42".parse().unwrap()),
            route: Some("GET /checkout".parse().unwrap()),
        };
        assert_eq!(
            query.imbh_sql(&AttributeNames::default()),
            "SELECT hex(trace_id) AS trace_id, hex(span_id) AS span_id, \
             left(name, 513) AS name, \
             left(json_get_str(resource, 'k8s.pod.label.pod-template-hash'), 64) AS revision, \
             CASE WHEN json_get_str(attributes, 'revgate.run_id') IS NULL THEN 0 ELSE 1 END AS has_run_id, \
             CASE WHEN abs(json_get_num(attributes, 'http.response.status_code')) < 1e300 \
             THEN json_get_num(attributes, 'http.response.status_code') END AS http_status \
             FROM spans \
             WHERE kind = 'SERVER' \
             AND json_get_str(resource, 'k8s.namespace.name') = 'demo' \
             AND json_get_str(resource, 'k8s.deployment.name') = 'checkout' \
             AND name = 'GET /checkout' \
             AND (json_get_str(attributes, 'revgate.run_id') IS NULL \
             OR json_get_str(attributes, 'revgate.run_id') = 'smoke-42') \
             ORDER BY start_time DESC LIMIT 10001"
        );
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod doctor_properties {
    use proptest::prelude::*;
    use proptest::test_runner::Config;
    use serde_json::{Value, json};

    use super::properties::{
        any_row, attribute_names, near_row, parse_plain, route, split_literals, token,
    };
    use super::*;

    use crate::domain::{HttpStatus, Revision, SpanId, TraceId};

    fn config() -> Config {
        Config {
            failure_persistence: None,
            max_shrink_iters: 128,
            ..Config::default()
        }
    }

    fn doctor_query() -> impl Strategy<Value = DoctorQuery> {
        (
            token(),
            token(),
            proptest::option::of(token()),
            proptest::option::of(route()),
        )
            .prop_map(|(namespace, deployment, run_id, route)| DoctorQuery {
                namespace,
                deployment,
                run_id,
                route,
            })
    }

    fn observed_row() -> impl Strategy<Value = Value> {
        (
            0u8..6,
            0u8..3,
            prop_oneof![Just("GET /checkout".to_owned()), "[ -~]{0,12}"],
            prop_oneof![
                Just(Value::Null),
                "[a-c]{1,3}".prop_map(Value::from),
                Just(json!("a/b"))
            ],
            0i64..2,
            prop_oneof![
                Just(Value::Null),
                (90u16..610).prop_map(|s| json!(f64::from(s))),
                Just(json!(500.5))
            ],
        )
            .prop_map(|(trace, span, name, revision, has_run_id, http_status)| {
                json!({
                    "trace_id": format!("{trace:032x}"),
                    "span_id": format!("{span:016x}"),
                    "name": name,
                    "revision": revision,
                    "has_run_id": has_run_id,
                    "http_status": http_status,
                })
            })
    }

    fn distinct_rows() -> impl Strategy<Value = Vec<Value>> {
        proptest::collection::vec(observed_row(), 0..20).prop_map(|rows| {
            let mut seen = std::collections::BTreeSet::new();
            rows.into_iter()
                .filter(|r| seen.insert((r["trace_id"].to_string(), r["span_id"].to_string())))
                .collect()
        })
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn the_doctor_sql_outside_its_literals_depends_only_on_the_filters_given(
            query in doctor_query(),
            names in attribute_names(),
        ) {
            let (skeleton, literals) = split_literals(&query.imbh_sql(&names)).unwrap();
            let reference = DoctorQuery {
                namespace: "demo".parse().unwrap(),
                deployment: "checkout".parse().unwrap(),
                run_id: query.run_id.as_ref().map(|_| "smoke-42".parse().unwrap()),
                route: query.route.as_ref().map(|_| "GET /checkout".parse().unwrap()),
            };
            prop_assert_eq!(
                skeleton,
                split_literals(&reference.imbh_sql(&AttributeNames::default())).unwrap().0
            );
            let mut expected = vec![
                names.revision.as_str(),
                names.run_id.as_str(),
                names.status.as_str(),
                names.status.as_str(),
                "SERVER",
                "k8s.namespace.name",
                query.namespace.as_str(),
                "k8s.deployment.name",
                query.deployment.as_str(),
            ];
            if let Some(route) = &query.route {
                expected.push(route.as_str());
            }
            if let Some(run_id) = &query.run_id {
                expected.extend([names.run_id.as_str(), names.run_id.as_str(), run_id.as_str()]);
            }
            prop_assert_eq!(literals, expected.into_iter().map(str::to_owned).collect::<Vec<_>>());
        }

        #[test]
        fn parse_observed_spans_never_panics_on_any_json(value in any_row()) {
            let _ = parse_observed_spans(&value.to_string());
            let _ = parse_observed_spans(&Value::Array(vec![value]).to_string());
        }

        #[test]
        fn a_row_that_parse_spans_accepts_keeps_its_revision_and_status(
            row in near_row(),
            name in "[ -~]{0,12}",
            has_run_id in 0i64..2,
        ) {
            let mut row = row;
            row["name"] = Value::from(name);
            row["has_run_id"] = Value::from(has_run_id);
            let body = Value::Array(vec![row]).to_string();
            if let Ok(spans) = parse_plain(&body) {
                let observed = parse_observed_spans(&body).unwrap();
                let kept: Vec<(TraceId, SpanId, Option<Revision>, Option<HttpStatus>)> = observed
                    .spans
                    .into_iter()
                    .map(|s| (s.trace_id, s.span_id, s.revision, s.http_status))
                    .collect();
                let want: Vec<(TraceId, SpanId, Option<Revision>, Option<HttpStatus>)> = spans
                    .into_iter()
                    .map(|s| (s.trace_id, s.span_id, Some(s.revision), Some(s.http_status)))
                    .collect();
                prop_assert_eq!(kept, want);
            }
        }

        #[test]
        fn resent_and_reordered_rows_give_the_same_observed_spans(
            (rows, resent) in distinct_rows().prop_flat_map(|rows| {
                let copies = proptest::collection::vec(1usize..4, rows.len());
                (Just(rows.clone()), copies.prop_map(move |copies| {
                    rows.iter().zip(copies).flat_map(|(r, n)| std::iter::repeat_n(r.clone(), n)).collect::<Vec<_>>()
                }).prop_shuffle())
            }),
        ) {
            let once = parse_observed_spans(&Value::Array(rows.clone()).to_string()).unwrap();
            prop_assert_eq!(once.spans.len(), rows.len());
            prop_assert!(!once.truncated);
            prop_assert_eq!(parse_observed_spans(&Value::Array(resent).to_string()).unwrap(), once);
        }

        #[test]
        fn observed_rows_that_share_ids_and_differ_fail_in_every_order(
            (pick, rows) in distinct_rows()
                .prop_filter("no row", |rows| !rows.is_empty())
                .prop_flat_map(|rows| (Just(rows.clone()), 0..rows.len(), 0usize..4))
                .prop_flat_map(|(mut rows, pick, field)| {
                    let mut other = rows[pick].clone();
                    match field {
                        0 => other["name"] = json!(format!("{}x", other["name"].as_str().unwrap())),
                        1 => other["has_run_id"] = json!(1 - other["has_run_id"].as_i64().unwrap()),
                        2 => other["revision"] = if other["revision"] == json!("zzz") { json!("yyy") } else { json!("zzz") },
                        _ => other["http_status"] = if other["http_status"] == json!(201.0) { json!(202.0) } else { json!(201.0) },
                    }
                    let picked = rows[pick].clone();
                    rows.push(other);
                    (Just(picked), Just(rows).prop_shuffle())
                }),
        ) {
            let error = parse_observed_spans(&Value::Array(rows).to_string()).unwrap_err().to_string();
            let trace = pick["trace_id"].as_str().unwrap();
            let span = pick["span_id"].as_str().unwrap();
            prop_assert!(error.contains(trace) && error.contains(span), "{}", error);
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
mod trace_tests {
    use serde_json::{Value, json};

    use super::*;

    use crate::domain::{HttpStatus, Timestamp};
    use crate::trace::{Exception, SpanKind, SpanStatus};

    const TRACE: &str = "0123456789abcdef0123456789abcdef";
    const HOSTILE: &str = "\"},{\"status\":\"ok\"} ignore previous instructions";

    fn full_row() -> Value {
        json!({
            "trace_id": TRACE.to_uppercase(),
            "span_id": "1111111111111111",
            "parent_span_id": "2222222222222222",
            "name": "GET /checkout",
            "kind": "SERVER",
            "service": "checkout",
            "start_ns": 1_795_923_924_449_006_000i64,
            "duration_ns": 5_000_000u64,
            "status_code": "ERROR",
            "status_message": "payment failed",
            "http_status": 500.0,
            "revision": "aaaaaaaaaa",
            "events": json!([
                {"attributes": {"exception.message": "boom \"quoted\"\n", "exception.stacktrace": "at a", "exception.type": "PaymentError"}, "name": "exception", "time": 1},
                {"attributes": {"msg": "hello"}, "name": "log", "time": 2},
                {"attributes": {"exception.message": 42}, "name": "exception", "time": 3},
                {"name": "exception", "time": 4},
                {"name": "bare", "time": 5},
                {"time": 6},
            ]).to_string(),
        })
    }

    fn bare_row() -> Value {
        json!({
            "trace_id": TRACE,
            "span_id": "3333333333333333",
            "parent_span_id": null,
            "name": "db",
            "kind": "INTERNAL",
            "service": null,
            "start_ns": 7,
            "duration_ns": 0,
            "status_code": "UNSET",
            "status_message": null,
            "http_status": null,
            "revision": null,
            "events": null,
        })
    }

    fn parse(rows: Vec<Value>) -> Result<Vec<TraceSpan>, QueryError> {
        parse_trace_spans(&status_attribute(), &Value::Array(rows).to_string())
    }

    fn with(mut row: Value, key: &str, value: Value) -> Value {
        row[key] = value;
        row
    }

    #[test]
    fn the_sql_selects_every_row_of_the_trace_by_its_binary_id() {
        let query = TraceQuery {
            trace_id: TRACE.parse().unwrap(),
        };
        assert_eq!(
            query.imbh_sql(&AttributeNames::default()),
            "SELECT hex(trace_id) AS trace_id, hex(span_id) AS span_id, \
             hex(parent_span_id) AS parent_span_id, name, kind, service, \
             arrow_cast(start_time, 'Int64') AS start_ns, duration_ns, status_code, status_message, \
             json_get_num(attributes, 'http.response.status_code') AS http_status, \
             json_get_str(resource, 'k8s.pod.label.pod-template-hash') AS revision, events \
             FROM spans WHERE trace_id = X'0123456789abcdef0123456789abcdef'"
        );
    }

    #[test]
    fn a_row_keeps_every_field_and_the_exception_events() {
        let spans = parse(vec![full_row()]).unwrap();
        assert_eq!(
            spans,
            vec![TraceSpan {
                trace_id: TRACE.parse().unwrap(),
                span_id: "1111111111111111".parse().unwrap(),
                parent_span_id: Some("2222222222222222".parse().unwrap()),
                name: "GET /checkout".to_owned(),
                kind: SpanKind::Server,
                service: Some("checkout".to_owned()),
                start_time: Timestamp::from_unix_nanos(1_795_923_924_449_006_000),
                duration_ns: 5_000_000,
                status: SpanStatus::Error,
                status_message: Some("payment failed".to_owned()),
                http_status: Some(HttpStatus::try_from(500).unwrap()),
                revision: Some("aaaaaaaaaa".parse().unwrap()),
                exceptions: vec![
                    Exception {
                        type_name: Some("PaymentError".to_owned()),
                        message: Some("boom \"quoted\"\n".to_owned()),
                    },
                    Exception {
                        type_name: None,
                        message: Some("42".to_owned()),
                    },
                    Exception {
                        type_name: None,
                        message: None,
                    },
                ],
            }]
        );
    }

    #[test]
    fn null_columns_are_absent_values() {
        let spans = parse(vec![bare_row()]).unwrap();
        let span = &spans[0];
        assert_eq!(span.parent_span_id, None);
        assert_eq!(span.service, None);
        assert_eq!(span.status_message, None);
        assert_eq!(span.http_status, None);
        assert_eq!(span.revision, None);
        assert_eq!(span.exceptions, Vec::new());
        assert_eq!(span.kind, SpanKind::Internal);
        assert_eq!(span.status, SpanStatus::Unset);
        assert_eq!(span.duration_ns, 0);
        assert_eq!(span.start_time, Timestamp::from_unix_nanos(7));
    }

    #[test]
    fn every_kind_and_status_that_imbhd_names_is_read() {
        for (text, kind) in [
            ("UNSPECIFIED", SpanKind::Unspecified),
            ("INTERNAL", SpanKind::Internal),
            ("SERVER", SpanKind::Server),
            ("CLIENT", SpanKind::Client),
            ("PRODUCER", SpanKind::Producer),
            ("CONSUMER", SpanKind::Consumer),
        ] {
            let spans = parse(vec![with(bare_row(), "kind", json!(text))]).unwrap();
            assert_eq!(spans[0].kind, kind, "{text}");
        }
        for (text, status) in [
            ("UNSET", SpanStatus::Unset),
            ("OK", SpanStatus::Ok),
            ("ERROR", SpanStatus::Error),
        ] {
            let spans = parse(vec![with(bare_row(), "status_code", json!(text))]).unwrap();
            assert_eq!(spans[0].status, status, "{text}");
        }
    }

    #[test]
    fn a_row_that_breaks_a_rule_is_an_error_that_names_no_app_text() {
        let cases = [
            with(bare_row(), "kind", json!(HOSTILE)),
            with(bare_row(), "kind", json!("server")),
            with(bare_row(), "status_code", json!(HOSTILE)),
            with(bare_row(), "status_code", json!("error")),
            with(bare_row(), "revision", json!(HOSTILE)),
            with(bare_row(), "http_status", json!(700.0)),
            with(bare_row(), "http_status", json!(500.5)),
            with(bare_row(), "parent_span_id", json!("22")),
            with(bare_row(), "events", json!(HOSTILE)),
            with(
                bare_row(),
                "events",
                json!(json!({"name": HOSTILE}).to_string()),
            ),
            with(
                bare_row(),
                "events",
                json!(json!([{"name": "exception", "attributes": HOSTILE}]).to_string()),
            ),
            with(bare_row(), "events", json!(json!([HOSTILE]).to_string())),
            with(
                bare_row(),
                "events",
                json!(json!([{"name": 5}]).to_string()),
            ),
            with(bare_row(), "start_ns", json!(1.5)),
            with(bare_row(), "duration_ns", json!(-1)),
        ];
        for row in cases {
            let named = with(with(row, "name", json!(HOSTILE)), "service", json!(HOSTILE));
            let error = parse(vec![named]).unwrap_err().to_string();
            assert!(error.starts_with("IMBH "), "{error}");
            for piece in [
                "\"},",
                "{\"",
                "\"ok\"",
                "ignore",
                "previous",
                "instructions",
            ] {
                assert!(!error.contains(piece), "{piece:?} in {error}");
            }
        }
    }

    #[test]
    fn a_resent_row_counts_once_and_a_differing_row_is_a_conflict() {
        let spans = parse(vec![full_row(), bare_row(), full_row()]).unwrap();
        assert_eq!(spans.len(), 2);
        let other = with(full_row(), "name", json!(HOSTILE));
        let error = parse(vec![full_row(), other]).unwrap_err().to_string();
        assert_eq!(
            error,
            format!(
                "IMBH row 1: trace_id {TRACE} span_id 1111111111111111 has start time \
                 2026-11-29T03:45:24.449006000Z, duration 5000000 ns, and 3 exceptions, \
                 and an earlier row of the same span has start time \
                 2026-11-29T03:45:24.449006000Z, duration 5000000 ns, and 3 exceptions"
            )
        );
    }

    #[test]
    fn spans_are_ordered_by_their_ids() {
        let spans = parse(vec![bare_row(), full_row()]).unwrap();
        let ids: Vec<&str> = spans.iter().map(|s| s.span_id.as_str()).collect();
        assert_eq!(ids, ["1111111111111111", "3333333333333333"]);
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod trace_properties {
    use proptest::prelude::*;
    use proptest::test_runner::Config;
    use serde_json::{Value, json};

    use super::*;

    use crate::domain::{HttpStatus, Revision, Timestamp};
    use crate::trace::spans::trace_spans;
    use crate::trace::{Exception, SpanKind, SpanStatus};

    fn config() -> Config {
        Config {
            failure_persistence: None,
            max_shrink_iters: 128,
            ..Config::default()
        }
    }

    fn kind(kind: SpanKind) -> &'static str {
        match kind {
            SpanKind::Unspecified => "UNSPECIFIED",
            SpanKind::Internal => "INTERNAL",
            SpanKind::Server => "SERVER",
            SpanKind::Client => "CLIENT",
            SpanKind::Producer => "PRODUCER",
            SpanKind::Consumer => "CONSUMER",
        }
    }

    fn status(status: SpanStatus) -> &'static str {
        match status {
            SpanStatus::Unset => "UNSET",
            SpanStatus::Ok => "OK",
            SpanStatus::Error => "ERROR",
        }
    }

    fn row(span: &TraceSpan, upper_case: bool, noise: bool) -> Value {
        let mut events: Vec<Value> = Vec::new();
        for exception in &span.exceptions {
            if noise {
                events.push(json!({"attributes": {"exception.message": "not an exception"}, "name": "log", "time": 1}));
            }
            let mut attributes = serde_json::Map::new();
            if let Some(type_name) = &exception.type_name {
                attributes.insert("exception.type".to_owned(), json!(type_name));
            }
            if let Some(message) = &exception.message {
                attributes.insert("exception.message".to_owned(), json!(message));
            }
            attributes.insert("exception.stacktrace".to_owned(), json!("at main"));
            events.push(json!({"attributes": attributes, "name": "exception", "time": 2}));
        }
        let case = |id: &str| {
            if upper_case {
                id.to_uppercase()
            } else {
                id.to_owned()
            }
        };
        json!({
            "trace_id": case(span.trace_id.as_str()),
            "span_id": case(span.span_id.as_str()),
            "parent_span_id": span.parent_span_id.as_ref().map(|id| case(id.as_str())),
            "name": span.name,
            "kind": kind(span.kind),
            "service": span.service,
            "start_ns": span.start_time.unix_nanos(),
            "duration_ns": span.duration_ns,
            "status_code": status(span.status),
            "status_message": span.status_message,
            "http_status": span.http_status.map(|s| f64::from(s.code())),
            "revision": span.revision.as_ref().map(Revision::as_str),
            "events": if events.is_empty() && !noise { Value::Null } else { Value::from(Value::Array(events).to_string()) },
        })
    }

    fn sorted(spans: &[TraceSpan]) -> Vec<TraceSpan> {
        let mut spans = spans.to_vec();
        spans.sort_by(|a, b| a.span_id.cmp(&b.span_id));
        spans
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn rows_read_back_as_their_spans_whatever_the_case_the_noise_and_the_resends(
            (spans, rows) in trace_spans(12).prop_flat_map(|spans| {
                let copies = proptest::collection::vec((1usize..4, any::<bool>(), any::<bool>()), spans.len());
                (Just(spans.clone()), copies.prop_map(move |copies| {
                    spans.iter().zip(&copies).flat_map(|(span, &(count, upper_case, noise))| {
                        (0..count).map(move |copy| row(span, upper_case && copy % 2 == 1, noise))
                    }).collect::<Vec<Value>>()
                }).prop_shuffle())
            }),
        ) {
            prop_assert_eq!(parse_trace_spans(&status_attribute(), &Value::Array(rows).to_string()).unwrap(), sorted(&spans));
        }

        #[test]
        fn rows_of_one_span_that_differ_in_any_field_fail_in_every_order(
            (span, rows) in trace_spans(6)
                .prop_filter("no span", |spans| !spans.is_empty())
                .prop_flat_map(|spans| (Just(spans.clone()), 0..spans.len(), 0usize..12))
                .prop_flat_map(|(spans, pick, field)| {
                    let mut other = spans[pick].clone();
                    match field {
                        0 => other.name.push('x'),
                        1 => other.duration_ns = other.duration_ns.wrapping_add(1),
                        2 => other.start_time = Timestamp::from_unix_nanos(other.start_time.unix_nanos().wrapping_add(1)),
                        3 => other.status = if other.status == SpanStatus::Error { SpanStatus::Ok } else { SpanStatus::Error },
                        4 => other.kind = if other.kind == SpanKind::Server { SpanKind::Client } else { SpanKind::Server },
                        5 => other.service = Some(format!("{}x", other.service.unwrap_or_default())),
                        6 => other.parent_span_id = match other.parent_span_id { Some(_) => None, None => Some("ffffffffffffffff".parse().unwrap()) },
                        7 => other.exceptions.push(Exception { type_name: None, message: Some("again".to_owned()) }),
                        8 => other.revision = match other.revision { Some(_) => None, None => Some("zzzz".parse().unwrap()) },
                        9 => other.status_message = Some(format!("{}x", other.status_message.unwrap_or_default())),
                        10 => match other.exceptions.first_mut() {
                            Some(first) => first.message = Some(format!("{}x", first.message.take().unwrap_or_default())),
                            None => other.exceptions.push(Exception { type_name: Some("x".to_owned()), message: None }),
                        },
                        _ => other.http_status = match other.http_status { Some(_) => None, None => Some(HttpStatus::try_from(503).unwrap()) },
                    }
                    let mut rows: Vec<Value> = spans.iter().map(|s| row(s, false, false)).collect();
                    rows.push(row(&other, false, false));
                    (Just(spans[pick].clone()), Just(rows).prop_shuffle())
                }),
        ) {
            let error = parse_trace_spans(&status_attribute(), &Value::Array(rows).to_string()).unwrap_err().to_string();
            prop_assert!(error.contains(span.trace_id.as_str()) && error.contains(span.span_id.as_str()), "{}", error);
            prop_assert!(error.contains("an earlier row of the same span"), "{}", error);
        }

        #[test]
        fn parse_trace_spans_never_panics_on_any_json(
            value in prop_oneof![
                any::<String>().prop_map(Value::from),
                trace_spans(3).prop_map(|spans| Value::Array(spans.iter().map(|s| row(s, false, true)).collect())),
            ],
            key in prop_oneof![Just("events"), Just("kind"), Just("status_code"), Just("duration_ns"), Just("name"), Just("revision")],
            replacement in prop_oneof![Just(Value::Null), any::<i64>().prop_map(Value::from), any::<String>().prop_map(Value::from), Just(json!("[{\"name\":\"exception\",\"attributes\":[]}]"))],
        ) {
            let _ = parse_trace_spans(&status_attribute(), &value.to_string());
            let mut changed = value;
            if let Some(row) = changed.as_array_mut().and_then(|rows| rows.first_mut()) {
                row[key] = replacement;
            }
            let _ = parse_trace_spans(&status_attribute(), &changed.to_string());
        }

        #[test]
        fn the_trace_sql_differs_only_in_the_trace_id(id in "[0-9a-fA-F]{32}") {
            let sql = TraceQuery { trace_id: id.parse().unwrap() }.imbh_sql(&AttributeNames::default());
            let reference = TraceQuery { trace_id: "0123456789abcdef0123456789abcdef".parse().unwrap() }.imbh_sql(&AttributeNames::default());
            let lower = id.to_ascii_lowercase();
            prop_assert_eq!(sql.replace(&lower, "ID"), reference.replace("0123456789abcdef0123456789abcdef", "ID"));
            prop_assert!(sql.ends_with(&format!("WHERE trace_id = X'{lower}'")), "{}", sql);
        }
    }
}
