//! The rows that a trace store answers with, and the rules that turn them into typed spans.
//! The SQL of every store selects the same columns with the same meaning, so the stores share
//! these parsers and the rule that keeps one row per `(trace_id, span_id)`.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use serde::{Deserialize, Deserializer};

use crate::diagnosis::{ObservedSpan, ObservedSpans};
use crate::domain::{
    AttributeName, CountedRequests, HttpStatus, Revision, RoutedSpan, Routes, ServerSpan, SpanId,
    StartTime, TimedSpan, TraceId,
};
use crate::store::{DOCTOR_ROW_LIMIT, DurationColumn, QueryError};
use crate::trace::{Exception, SpanKind, SpanStatus, TraceSpan};

#[derive(Deserialize)]
#[serde(untagged)]
enum StatusValue {
    Number(f64),
    Text(String),
}

/// The status column: a JSON number, a text, or null. imbhd answers with the `f64` of
/// `json_get_num` or null. ClickHouse answers with the text of the attribute, which the
/// Collector exporter stores for every type of value, and the empty string for a missing
/// attribute. A text is the number that Rust's `f64` parser reads from it, or none.
fn status_value<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    Ok(match Option::<StatusValue>::deserialize(deserializer)? {
        Some(StatusValue::Number(number)) => Some(number),
        Some(StatusValue::Text(text)) => text.parse().ok(),
        None => None,
    })
}

/// A SERVER span in a row: its IDs, revision, and status.
#[derive(Deserialize)]
pub struct Row {
    trace_id: String,
    span_id: String,
    revision: String,
    #[serde(default, deserialize_with = "status_value")]
    http_status: Option<f64>,
}

/// A row of the query of `compare`: the span, its name, and its duration in nanoseconds when
/// the query selects it.
#[derive(Deserialize)]
pub struct RouteRow {
    #[serde(flatten)]
    row: Row,
    route: String,
    #[serde(default)]
    duration_ns: Option<u64>,
}

/// The duration of a span: a whole number of nanoseconds below 2^63. imbhd stores the duration
/// of a span that ends before it starts as 0, and ClickHouse stores it as the difference
/// wrapped to a `UInt64` at or above 2^63, so a duration at or above 2^63 reads as 0 and both
/// stores give the same duration for the same span.
fn duration(value: Option<u64>) -> Result<u64, String> {
    let value = value.ok_or("duration_ns is missing")?;
    Ok(if value >> 63 == 0 { value } else { 0 })
}

/// A row of the request counts of `compare --rate-from metrics`: the requests of one route,
/// revision, and status in the window of the run, and whether every series of it reached the
/// end of the window. imbhd answers with the sum of a `UInt64` column as a JSON text.
#[derive(Deserialize)]
pub struct CountRow {
    route: String,
    revision: String,
    #[serde(default, deserialize_with = "status_value")]
    http_status: Option<f64>,
    #[serde(default)]
    requests: serde_json::Value,
    settled: u8,
}

fn requests(value: &serde_json::Value) -> Result<u64, String> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        .ok_or_else(|| "requests is not a whole number at or above 0".to_owned())
}

fn parse_count_row(
    status: &AttributeName,
    routes: &Routes,
    row: CountRow,
) -> Result<CountedRequests, String> {
    Ok(CountedRequests {
        route: routes
            .find(&row.route)
            .ok_or("route is not one of the --route values")?
            .clone(),
        revision: row.revision.parse::<Revision>()?,
        http_status: required_status(status, row.http_status)?,
        requests: requests(&row.requests)?,
        settled: row.settled != 0,
    })
}

/// Parses the rows of the request counts. An error names the store and the row.
pub fn counts(
    store: &str,
    status: &AttributeName,
    routes: &Routes,
    rows: Vec<CountRow>,
) -> Result<Vec<CountedRequests>, QueryError> {
    rows.into_iter()
        .enumerate()
        .map(|(index, row)| {
            parse_count_row(status, routes, row)
                .map_err(|e| QueryError::new(format!("{store} row {index}: {e}")))
        })
        .collect()
}

/// A row of the query of `revisions`: the span and its start in nanoseconds since the Unix
/// epoch.
#[derive(Deserialize)]
pub struct TimedRow {
    #[serde(flatten)]
    row: Row,
    start_ns: i64,
}

/// A row of the query of `doctor`, with each value reduced to what a check reads.
#[derive(Deserialize)]
pub struct ObservedRow {
    trace_id: String,
    span_id: String,
    name: String,
    revision: Option<String>,
    has_run_id: i64,
    #[serde(default, deserialize_with = "status_value")]
    http_status: Option<f64>,
}

/// A row of the query of `trace`. `events` holds the events of the span in the form of the
/// store, which the store turns into `Event` values.
#[derive(Deserialize)]
pub struct TraceRow<E> {
    trace_id: String,
    span_id: String,
    parent_span_id: Option<String>,
    name: String,
    kind: String,
    service: Option<String>,
    start_ns: i64,
    duration_ns: u64,
    status_code: String,
    status_message: Option<String>,
    #[serde(default, deserialize_with = "status_value")]
    http_status: Option<f64>,
    revision: Option<String>,
    events: E,
}

/// An event of a span. imbhd stores it as a JSON object and leaves out the name of an event
/// without a name and the attributes of an event without attributes.
#[derive(Deserialize)]
pub struct Event {
    pub name: Option<String>,
    #[serde(default)]
    pub attributes: serde_json::Map<String, serde_json::Value>,
}

/// A status must be a whole number from 100 to 599. An error is the rest of a sentence
/// whose subject is the status attribute.
fn http_status(value: Option<f64>) -> Result<HttpStatus, String> {
    let value =
        value.ok_or(" is missing, or is neither a number nor a numeric string".to_owned())?;
    if value.fract() != 0.0 || !(0.0..=f64::from(u16::MAX)).contains(&value) {
        return Err(format!(" is not a whole number from 100 to 599: {value}"));
    }
    HttpStatus::try_from(value as u16).map_err(|e| format!(": {e}"))
}

/// The status of a row that must have one. An error names the status attribute.
fn required_status(attribute: &AttributeName, value: Option<f64>) -> Result<HttpStatus, String> {
    http_status(value).map_err(|rest| format!("{attribute}{rest}"))
}

fn parse_row(status: &AttributeName, row: Row) -> Result<ServerSpan, String> {
    Ok(ServerSpan {
        trace_id: row.trace_id.parse::<TraceId>()?,
        span_id: row.span_id.parse::<SpanId>()?,
        revision: row.revision.parse::<Revision>()?,
        http_status: required_status(status, row.http_status)?,
        duration_ns: None,
    })
}

/// The name of a row must be one of the routes. The error does not repeat the name, which
/// the app wrote.
fn parse_route_row(
    status: &AttributeName,
    routes: &Routes,
    durations: DurationColumn,
    row: RouteRow,
) -> Result<RoutedSpan, String> {
    let mut span = parse_row(status, row.row)?;
    if durations == DurationColumn::Read {
        span.duration_ns = Some(duration(row.duration_ns)?);
    }
    let route = routes
        .find(&row.route)
        .ok_or("route is not one of the --route values")?;
    Ok(RoutedSpan {
        route: route.clone(),
        span,
    })
}

fn parse_timed_row(status: &AttributeName, timed: TimedRow) -> Result<TimedSpan, String> {
    Ok(TimedSpan {
        span: parse_row(status, timed.row)?,
        start_time: StartTime::from_unix_nanos(timed.start_ns),
    })
}

/// Joins the parts of a description: "a and b" for two parts, "a, b, and c" for more.
fn listed(parts: &[String]) -> String {
    match parts.split_last() {
        Some((last, init)) if init.len() > 1 => format!("{}, and {last}", init.join(", ")),
        _ => parts.join(" and "),
    }
}

fn span_parts(span: &ServerSpan) -> Vec<String> {
    let mut parts = vec![
        format!("revision {}", span.revision),
        format!("status {}", span.http_status.code()),
    ];
    parts.extend(span.duration_ns.map(|ns| format!("duration {ns} ns")));
    parts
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
/// repeat a record give one record. Rows that share the IDs and differ are an error that
/// names the store, the row, and both records.
fn distinct<R, T: PartialEq>(
    store: &str,
    rows: Vec<R>,
    parse: impl Fn(R) -> Result<T, String>,
    ids: impl Fn(&T) -> (TraceId, SpanId),
    describe: impl Fn(&T) -> String,
) -> Result<Vec<T>, QueryError> {
    let mut records = BTreeMap::new();
    for (index, row) in rows.into_iter().enumerate() {
        let record =
            parse(row).map_err(|e| QueryError::new(format!("{store} row {index}: {e}")))?;
        match records.entry(ids(&record)) {
            Entry::Vacant(entry) => {
                entry.insert(record);
            }
            Entry::Occupied(entry) if entry.get() == &record => {}
            Entry::Occupied(entry) => {
                let ((trace_id, span_id), earlier) = (entry.key(), entry.get());
                return Err(QueryError::new(format!(
                    "{store} row {index}: trace_id {} span_id {} has {}, \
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

/// Names a span of `compare` by its revision and status, and by its route when the query
/// names more than one.
fn describe_routed_span(routes: &Routes) -> impl Fn(&RoutedSpan) -> String {
    let several = routes.as_slice().len() > 1;
    move |routed| {
        let route = several.then(|| format!("route '{}'", routed.route.as_str()));
        listed(
            &route
                .into_iter()
                .chain(span_parts(&routed.span))
                .collect::<Vec<_>>(),
        )
    }
}

/// One span per `(trace_id, span_id)` of the rows of `compare`, ordered by those IDs. Rows
/// that repeat a span with the same route, revision, status, and duration give one span. Rows
/// that share the IDs and differ are an error, and so is a row whose name is not one of
/// `routes`.
pub fn spans(
    store: &str,
    status: &AttributeName,
    routes: &Routes,
    durations: DurationColumn,
    rows: Vec<RouteRow>,
) -> Result<Vec<RoutedSpan>, QueryError> {
    let ids = |routed: &RoutedSpan| (routed.span.trace_id.clone(), routed.span.span_id.clone());
    let parse = |row| parse_route_row(status, routes, durations, row);
    distinct(store, rows, parse, ids, describe_routed_span(routes))
}

/// One span per `(trace_id, span_id)` of the rows of `revisions`, with the rules of `spans`.
/// Rows of one span that differ in start time are also an error.
pub fn timed_spans(
    store: &str,
    status: &AttributeName,
    rows: Vec<TimedRow>,
) -> Result<Vec<TimedSpan>, QueryError> {
    let ids = |timed: &TimedSpan| (timed.span.trace_id.clone(), timed.span.span_id.clone());
    let parse = |row| parse_timed_row(status, row);
    distinct(store, rows, parse, ids, describe_timed_span)
}

fn parse_observed_row(row: ObservedRow) -> Result<ObservedSpan, String> {
    Ok(ObservedSpan {
        trace_id: row.trace_id.parse::<TraceId>()?,
        span_id: row.span_id.parse::<SpanId>()?,
        name: row.name,
        revision: row.revision.and_then(|r| r.parse::<Revision>().ok()),
        has_run_id: match row.has_run_id {
            0 => false,
            1 => true,
            other => return Err(format!("has_run_id must be 0 or 1, got {other}")),
        },
        http_status: http_status(row.http_status).ok(),
    })
}

fn describe_observed_span(span: &ObservedSpan) -> String {
    format!(
        "revision {}, {} run ID, status {}, and name {:?}",
        span.revision
            .as_ref()
            .map_or_else(|| "none".to_owned(), Revision::to_string),
        if span.has_run_id { "a" } else { "no" },
        span.http_status
            .map_or_else(|| "none".to_owned(), |s| s.code().to_string()),
        span.name
    )
}

/// One span per `(trace_id, span_id)` of the rows of `doctor`, ordered by those IDs. A missing
/// or malformed revision, run ID, or status is an observation. Rows past `DOCTOR_ROW_LIMIT`
/// are dropped and mark the result truncated. Rows of one span that differ are an error.
pub fn observed_spans(
    store: &str,
    mut rows: Vec<ObservedRow>,
) -> Result<ObservedSpans, QueryError> {
    let truncated = rows.len() > DOCTOR_ROW_LIMIT;
    rows.truncate(DOCTOR_ROW_LIMIT);
    let ids = |span: &ObservedSpan| (span.trace_id.clone(), span.span_id.clone());
    let spans = distinct(store, rows, parse_observed_row, ids, describe_observed_span)?;
    Ok(ObservedSpans { spans, truncated })
}

/// The OpenTelemetry span kinds in upper case.
fn span_kind(text: &str) -> Result<SpanKind, String> {
    match text {
        "UNSPECIFIED" => Ok(SpanKind::Unspecified),
        "INTERNAL" => Ok(SpanKind::Internal),
        "SERVER" => Ok(SpanKind::Server),
        "CLIENT" => Ok(SpanKind::Client),
        "PRODUCER" => Ok(SpanKind::Producer),
        "CONSUMER" => Ok(SpanKind::Consumer),
        _ => Err("kind is not an OpenTelemetry span kind".to_owned()),
    }
}

/// The OpenTelemetry status codes in upper case.
fn span_status(text: &str) -> Result<SpanStatus, String> {
    match text {
        "UNSET" => Ok(SpanStatus::Unset),
        "OK" => Ok(SpanStatus::Ok),
        "ERROR" => Ok(SpanStatus::Error),
        _ => Err("status_code is not an OpenTelemetry status code".to_owned()),
    }
}

/// The text of an attribute: a JSON string as it is, any other value as its JSON text.
fn attribute_text(value: Option<&serde_json::Value>) -> Option<String> {
    value.map(|value| match value {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    })
}

/// The `exception` events, in their stored order.
fn exceptions(events: Vec<Event>) -> Vec<Exception> {
    events
        .into_iter()
        .filter(|event| event.name.as_deref() == Some("exception"))
        .map(|event| Exception {
            type_name: attribute_text(event.attributes.get("exception.type")),
            message: attribute_text(event.attributes.get("exception.message")),
        })
        .collect()
}

fn parse_trace_row<E>(
    status: &AttributeName,
    row: TraceRow<E>,
    events: &impl Fn(E) -> Result<Vec<Event>, String>,
) -> Result<TraceSpan, String> {
    Ok(TraceSpan {
        trace_id: row.trace_id.parse::<TraceId>()?,
        span_id: row.span_id.parse::<SpanId>()?,
        parent_span_id: row
            .parent_span_id
            .map(|id| id.parse::<SpanId>())
            .transpose()?,
        name: row.name,
        kind: span_kind(&row.kind)?,
        service: row.service,
        start_time: StartTime::from_unix_nanos(row.start_ns),
        duration_ns: row.duration_ns,
        status: span_status(&row.status_code)?,
        status_message: row.status_message,
        http_status: row
            .http_status
            .map(|value| required_status(status, Some(value)))
            .transpose()?,
        revision: row
            .revision
            .map(|revision| revision.parse::<Revision>())
            .transpose()?,
        exceptions: exceptions(events(row.events)?),
    })
}

/// Names the fields of a span that hold no text from the app.
fn describe_trace_span(span: &TraceSpan) -> String {
    format!(
        "start time {}, duration {} ns, and {} exceptions",
        span.start_time,
        span.duration_ns,
        span.exceptions.len()
    )
}

/// One span per `(trace_id, span_id)` of the rows of `trace`, ordered by those IDs. `events`
/// reads the events of a row. Rows that repeat a span give one span. Rows that share the IDs
/// and differ in any field are an error. An error names no text that the app wrote.
pub fn trace_spans<E>(
    store: &str,
    status: &AttributeName,
    rows: Vec<TraceRow<E>>,
    events: impl Fn(E) -> Result<Vec<Event>, String>,
) -> Result<Vec<TraceSpan>, QueryError> {
    let ids = |span: &TraceSpan| (span.trace_id.clone(), span.span_id.clone());
    let parse = |row| parse_trace_row(status, row, &events);
    distinct(store, rows, parse, ids, describe_trace_span)
}
