//! The boundary to the HTTP API of Grafana Tempo: the TraceQL that selects the SERVER spans of
//! revgate, the search and trace endpoints, and their answers turned into the rows of
//! `crate::rows`. Every value reaches TraceQL as a quoted string.

use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::diagnosis::ObservedSpans;
use crate::domain::{AttributeName, AttributeNames, RoutedSpan, Routes, TimedSpan};
use crate::rows::{self, Event, ObservedRow, RouteRow, TimedRow, TraceRow};
use crate::store::{
    self, CaCertificates, DOCTOR_ROW_LIMIT, DoctorQuery, DurationColumn, QueryError, RevisionQuery,
    SpanQuery, TraceQuery, TraceStore,
};
use crate::trace::TraceSpan;

const STORE: &str = "Tempo";

/// The most traces that one search asks for. An answer with this many traces may be cut, and
/// revgate rejects it.
pub const SEARCH_LIMIT: usize = 100_000;

/// The most matching spans of one trace that a search asks for. A trace with more matching
/// spans is cut, and revgate rejects the answer.
pub const SPANS_PER_TRACE: u64 = 100;

/// The longest span name and revision that `doctor` reads, as the ClickHouse query cuts them.
const DOCTOR_NAME_CHARS: usize = 513;
const DOCTOR_REVISION_CHARS: usize = 64;

/// The value that a Tempo search shows for a selected attribute with no value it can read.
const NO_VALUE: &str = "nil";

/// A TraceQL string: the value in double quotes with each backslash and quote escaped.
pub fn string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn resource(name: &AttributeName) -> String {
    format!("resource.{}", string(name.as_str()))
}

fn span(name: &AttributeName) -> String {
    format!("span.{}", string(name.as_str()))
}

fn any_of<'a>(field: &str, values: impl Iterator<Item = &'a str>) -> String {
    let each: Vec<String> = values
        .map(|value| format!("{field} = {}", string(value)))
        .collect();
    format!("({})", each.join(" || "))
}

fn deployment_filter(namespace: &str, deployment: &str) -> String {
    format!(
        "kind = server && resource.\"k8s.namespace.name\" = {} && resource.\"k8s.deployment.name\" = {}",
        string(namespace),
        string(deployment)
    )
}

/// One search: the TraceQL and the most traces that it asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Search {
    pub traceql: String,
    pub limit: usize,
}

impl SpanQuery {
    /// The search of this query for Tempo.
    pub fn tempo_search(&self, attributes: &AttributeNames) -> Search {
        let filters = [
            deployment_filter(self.namespace.as_str(), self.deployment.as_str()),
            format!(
                "{} = {}",
                span(&attributes.run_id),
                string(self.run_id.as_str())
            ),
            any_of("name", self.routes.as_slice().iter().map(|r| r.as_str())),
            any_of(
                &resource(&attributes.revision),
                [self.baseline.as_str(), self.candidate.as_str()].into_iter(),
            ),
        ];
        Search {
            traceql: format!(
                "{{ {} }} | select(name, {}, {})",
                filters.join(" && "),
                resource(&attributes.revision),
                span(&attributes.status)
            ),
            limit: SEARCH_LIMIT,
        }
    }
}

impl RevisionQuery {
    /// The search of this query for Tempo.
    pub fn tempo_search(&self, attributes: &AttributeNames) -> Search {
        let mut filters = vec![
            deployment_filter(self.namespace.as_str(), self.deployment.as_str()),
            format!("{} != nil", resource(&attributes.revision)),
        ];
        if let Some(run_id) = &self.run_id {
            filters.push(format!(
                "{} = {}",
                span(&attributes.run_id),
                string(run_id.as_str())
            ));
        }
        if let Some(route) = &self.route {
            filters.push(format!("name = {}", string(route.as_str())));
        }
        Search {
            traceql: format!(
                "{{ {} }} | select({}, {})",
                filters.join(" && "),
                resource(&attributes.revision),
                span(&attributes.status)
            ),
            limit: SEARCH_LIMIT,
        }
    }
}

impl DoctorQuery {
    /// The search of this query for Tempo, for one trace past the limit.
    pub fn tempo_search(&self, attributes: &AttributeNames) -> Search {
        let mut filters = vec![deployment_filter(
            self.namespace.as_str(),
            self.deployment.as_str(),
        )];
        if let Some(route) = &self.route {
            filters.push(format!("name = {}", string(route.as_str())));
        }
        if let Some(run_id) = &self.run_id {
            let run_id_field = span(&attributes.run_id);
            filters.push(format!(
                "({run_id_field} = {} || {run_id_field} = nil)",
                string(run_id.as_str())
            ));
        }
        Search {
            traceql: format!(
                "{{ {} }} | select(name, {}, {}, {})",
                filters.join(" && "),
                resource(&attributes.revision),
                span(&attributes.run_id),
                span(&attributes.status)
            ),
            limit: DOCTOR_ROW_LIMIT + 1,
        }
    }
}

/// The answer of `GET /api/search`.
#[derive(Deserialize)]
struct SearchAnswer {
    #[serde(default)]
    traces: Vec<FoundTrace>,
    metrics: Option<SearchMetrics>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchMetrics {
    completed_jobs: std::num::NonZeroU32,
    total_jobs: std::num::NonZeroU32,
}

#[derive(Deserialize)]
struct FoundTrace {
    #[serde(rename = "traceID")]
    trace_id: String,
    #[serde(rename = "spanSets")]
    span_sets: Vec<SpanSet>,
}

#[derive(Deserialize)]
struct SpanSet {
    #[serde(default)]
    spans: Vec<FoundSpan>,
    #[serde(default)]
    matched: u64,
}

#[derive(Deserialize)]
struct FoundSpan {
    #[serde(rename = "spanID")]
    span_id: String,
    name: Option<String>,
    #[serde(rename = "startTimeUnixNano")]
    start_ns: String,
    #[serde(rename = "durationNanos")]
    duration_ns: Option<String>,
    #[serde(default)]
    attributes: Vec<KeyValue>,
}

#[derive(Deserialize)]
struct KeyValue {
    key: String,
    value: AnyValue,
}

/// An OTLP attribute value in the JSON of Tempo: a string, or a 64-bit integer as a string.
#[derive(Deserialize)]
struct AnyValue {
    #[serde(rename = "stringValue")]
    string: Option<String>,
    #[serde(rename = "intValue")]
    int: Option<String>,
}

impl AnyValue {
    /// The value as JSON for a row: an integer as a number, and `null` for a value of any
    /// other type.
    fn json(&self) -> Value {
        match (&self.int, &self.string) {
            (Some(int), _) => int.parse::<i64>().map_or(Value::Null, Value::from),
            (None, Some(text)) => Value::String(text.clone()),
            (None, None) => Value::Null,
        }
    }
}

/// A trace ID of 32 hexadecimal digits. Tempo leaves out the leading zeros of a trace ID in
/// a search answer.
fn trace_id(id: &str) -> String {
    format!("{id:0>32}")
}

/// A span of a search with its trace ID and the attributes that the search selected.
struct Found {
    trace_id: String,
    span: FoundSpan,
}

impl Found {
    /// The selected value of an attribute. Tempo shows a value that it cannot select, or an
    /// attribute that a `nil` filter matched, as the string `"nil"`.
    fn attribute(&self, name: &AttributeName) -> Option<&AnyValue> {
        self.span
            .attributes
            .iter()
            .find(|attribute| attribute.key == name.as_str())
            .map(|attribute| &attribute.value)
            .filter(|value| value.string.as_deref() != Some(NO_VALUE))
    }

    fn text(&self, name: &AttributeName) -> Option<String> {
        self.attribute(name).and_then(|value| value.string.clone())
    }

    fn status(&self, name: &AttributeName) -> Value {
        self.attribute(name).map_or(Value::Null, AnyValue::json)
    }

    fn ids(&self) -> (String, String) {
        (trace_id(&self.trace_id), self.span.span_id.clone())
    }

    fn start_ns(&self) -> Value {
        self.span
            .start_ns
            .parse::<i64>()
            .map_or(Value::Null, Value::from)
    }
}

/// The spans of a search answer, and whether the answer may be cut: it holds `limit` traces,
/// or a trace with more matching spans than it shows.
struct Answer {
    found: Vec<Found>,
    cut: Option<String>,
}

fn search_answer(body: &str, limit: usize) -> Result<Answer, QueryError> {
    let answer: SearchAnswer = serde_json::from_str(body).map_err(|e| {
        QueryError::new(format!(
            "Tempo response is not a search answer: line {}, column {}",
            e.line(),
            e.column()
        ))
    })?;
    match answer.metrics {
        Some(metrics) if metrics.completed_jobs == metrics.total_jobs => {}
        None if answer.traces.is_empty() => {}
        _ => {
            return Err(QueryError::new(
                "Tempo search job completion is unconfirmed".into(),
            ));
        }
    }
    let mut cut = (answer.traces.len() >= limit).then(|| {
        format!("Tempo returned {limit} traces, the most that revgate asks for, so the answer may be cut")
    });
    let mut found = Vec::new();
    for trace in answer.traces {
        for set in trace.span_sets {
            if set.matched > set.spans.len() as u64 {
                cut.get_or_insert_with(|| {
                    format!(
                        "Tempo returned {} of the {} matching spans of trace {}, so the answer is cut",
                        set.spans.len(),
                        set.matched,
                        trace_id(&trace.trace_id)
                    )
                });
            }
            found.extend(set.spans.into_iter().map(|span| Found {
                trace_id: trace.trace_id.clone(),
                span,
            }));
        }
    }
    Ok(Answer { found, cut })
}

/// The spans of a search answer that is not cut. A cut answer is an error.
fn found_spans(body: &str) -> Result<Vec<Found>, QueryError> {
    let answer = search_answer(body, SEARCH_LIMIT)?;
    match answer.cut {
        Some(message) => Err(QueryError::new(message)),
        None => Ok(answer.found),
    }
}

fn decode<R: for<'de> Deserialize<'de>>(rows: Vec<Value>) -> Result<Vec<R>, QueryError> {
    rows.into_iter()
        .map(serde_json::from_value)
        .collect::<Result<_, _>>()
        .map_err(|e| QueryError::new(format!("Tempo span does not fit a row: {e}")))
}

/// Parses a search answer of `SpanQuery::tempo_search` with `rows::spans`.
pub fn parse_spans(
    attributes: &AttributeNames,
    routes: &Routes,
    durations: DurationColumn,
    body: &str,
) -> Result<Vec<RoutedSpan>, QueryError> {
    let rows = found_spans(body)?
        .into_iter()
        .map(|found| {
            let (trace_id, span_id) = found.ids();
            let duration_ns = match durations {
                DurationColumn::Skip => Value::Null,
                DurationColumn::Read => found
                    .span
                    .duration_ns
                    .as_deref()
                    .and_then(|d| d.parse::<u64>().ok())
                    .map_or(Value::Null, Value::from),
            };
            json!({
                "trace_id": trace_id,
                "span_id": span_id,
                "route": found.span.name.clone().unwrap_or_default(),
                "revision": found.text(&attributes.revision).unwrap_or_default(),
                "http_status": found.status(&attributes.status),
                "duration_ns": duration_ns,
            })
        })
        .collect();
    rows::spans(
        STORE,
        &attributes.status,
        routes,
        durations,
        decode::<RouteRow>(rows)?,
    )
}

/// Parses a search answer of `RevisionQuery::tempo_search` with `rows::timed_spans`.
pub fn parse_timed_spans(
    attributes: &AttributeNames,
    body: &str,
) -> Result<Vec<TimedSpan>, QueryError> {
    let rows = found_spans(body)?
        .into_iter()
        .map(|found| {
            let (trace_id, span_id) = found.ids();
            json!({
                "trace_id": trace_id,
                "span_id": span_id,
                "revision": found.text(&attributes.revision).unwrap_or_default(),
                "http_status": found.status(&attributes.status),
                "start_ns": found.start_ns(),
            })
        })
        .collect();
    rows::timed_spans(STORE, &attributes.status, decode::<TimedRow>(rows)?)
}

/// Parses a search answer of `DoctorQuery::tempo_search` with `rows::observed_spans`. Past the
/// limit, the spans are those of the traces that Tempo found first, not the latest.
pub fn parse_observed_spans(
    attributes: &AttributeNames,
    body: &str,
) -> Result<ObservedSpans, QueryError> {
    let answer = search_answer(body, DOCTOR_ROW_LIMIT + 1)?;
    let rows = answer
        .found
        .into_iter()
        .map(|found| {
            let (trace_id, span_id) = found.ids();
            json!({
                "trace_id": trace_id,
                "span_id": span_id,
                "name": found.span.name.clone().unwrap_or_default().chars().take(DOCTOR_NAME_CHARS).collect::<String>(),
                "revision": found
                    .text(&attributes.revision)
                    .map(|r| r.chars().take(DOCTOR_REVISION_CHARS).collect::<String>()),
                "has_run_id": i64::from(found.attribute(&attributes.run_id).is_some()),
                "http_status": found.status(&attributes.status),
            })
        })
        .collect();
    let mut observed = rows::observed_spans(STORE, decode::<ObservedRow>(rows)?)?;
    observed.truncated |= answer.cut.is_some();
    Ok(observed)
}

/// The answer of `GET /api/v2/traces/<id>`: the trace as OTLP JSON, with base64 IDs.
#[derive(Deserialize)]
struct TraceAnswer {
    trace: Otlp,
}

#[derive(Deserialize)]
struct Otlp {
    #[serde(default, rename = "resourceSpans")]
    resource_spans: Vec<ResourceSpans>,
}

#[derive(Deserialize)]
struct ResourceSpans {
    #[serde(default)]
    resource: Resource,
    #[serde(default, rename = "scopeSpans")]
    scope_spans: Vec<ScopeSpans>,
}

#[derive(Deserialize, Default)]
struct Resource {
    #[serde(default)]
    attributes: Vec<KeyValue>,
}

#[derive(Deserialize)]
struct ScopeSpans {
    #[serde(default)]
    spans: Vec<OtlpSpan>,
}

#[derive(Deserialize)]
struct OtlpSpan {
    #[serde(rename = "traceId")]
    trace_id: String,
    #[serde(rename = "spanId")]
    span_id: String,
    #[serde(rename = "parentSpanId")]
    parent_span_id: Option<String>,
    name: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(rename = "startTimeUnixNano")]
    start_ns: String,
    #[serde(rename = "endTimeUnixNano")]
    end_ns: String,
    #[serde(default)]
    attributes: Vec<KeyValue>,
    #[serde(default)]
    events: Vec<OtlpEvent>,
    #[serde(default)]
    status: OtlpStatus,
}

#[derive(Deserialize)]
struct OtlpEvent {
    name: Option<String>,
    #[serde(default)]
    attributes: Vec<KeyValue>,
}

#[derive(Deserialize, Default)]
struct OtlpStatus {
    code: Option<String>,
    message: Option<String>,
}

/// Decodes standard base64 with padding into lowercase hexadecimal.
fn base64_hex(text: &str) -> Result<String, String> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let digits = text.trim_end_matches('=');
    if !text.len().is_multiple_of(4) || text.len() - digits.len() > 2 {
        return Err("an ID is not base64".to_owned());
    }
    let mut bits: u32 = 0;
    let mut count = 0;
    let mut hex = String::new();
    for byte in digits.bytes() {
        let value = ALPHABET
            .iter()
            .position(|&c| c == byte)
            .ok_or("an ID is not base64")?;
        bits = (bits << 6) + value as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            hex.push_str(&format!("{:02x}", (bits >> count) & 0xff));
        }
    }
    Ok(hex)
}

fn attribute_map(attributes: &[KeyValue]) -> serde_json::Map<String, Value> {
    attributes
        .iter()
        .map(|attribute| (attribute.key.clone(), attribute.value.json()))
        .collect()
}

fn otlp_row(
    attributes: &AttributeNames,
    resource: &serde_json::Map<String, Value>,
    span: OtlpSpan,
) -> Result<TraceRow<Vec<Event>>, String> {
    let start = span
        .start_ns
        .parse::<i64>()
        .map_err(|_| "startTimeUnixNano is not a whole number")?;
    let end = span
        .end_ns
        .parse::<i64>()
        .map_err(|_| "endTimeUnixNano is not a whole number")?;
    let own = attribute_map(&span.attributes);
    let events: Vec<Value> = span
        .events
        .iter()
        .map(|event| json!({"name": event.name, "attributes": attribute_map(&event.attributes)}))
        .collect();
    let kind = span.kind.as_deref().unwrap_or("SPAN_KIND_UNSPECIFIED");
    let status = span.status.code.as_deref().unwrap_or("STATUS_CODE_UNSET");
    let row = json!({
        "trace_id": base64_hex(&span.trace_id)?,
        "span_id": base64_hex(&span.span_id)?,
        "parent_span_id": span.parent_span_id.as_deref().filter(|id| !id.is_empty()).map(base64_hex).transpose()?,
        "name": span.name,
        "kind": kind.strip_prefix("SPAN_KIND_").unwrap_or(kind),
        "service": resource.get("service.name").and_then(Value::as_str),
        "start_ns": start,
        "duration_ns": u64::try_from(end.saturating_sub(start)).unwrap_or(0),
        "status_code": status.strip_prefix("STATUS_CODE_").unwrap_or(status),
        "status_message": span.status.message.filter(|m| !m.is_empty()),
        "http_status": own.get(attributes.status.as_str()).cloned().unwrap_or(Value::Null),
        "revision": resource.get(attributes.revision.as_str()).and_then(Value::as_str),
        "events": events,
    });
    serde_json::from_value(row).map_err(|e| format!("a span does not fit a row: {e}"))
}

/// Parses the answer of `GET /api/v2/traces/<id>` with `rows::trace_spans`. `None`, the
/// answer to a trace that Tempo does not hold, has no spans.
pub fn parse_trace_spans(
    attributes: &AttributeNames,
    body: Option<&str>,
) -> Result<Vec<TraceSpan>, QueryError> {
    let Some(body) = body else {
        return Ok(Vec::new());
    };
    let answer: TraceAnswer = serde_json::from_str(body)
        .map_err(|e| QueryError::new(format!("Tempo response is not a trace answer: {e}")))?;
    let mut rows = Vec::new();
    for resource_spans in answer.trace.resource_spans {
        let resource = attribute_map(&resource_spans.resource.attributes);
        for scope in resource_spans.scope_spans {
            for span in scope.spans {
                rows.push(otlp_row(attributes, &resource, span).map_err(|e| {
                    QueryError::new(format!(
                        "Tempo returned a span that revgate cannot read: {e}"
                    ))
                })?);
            }
        }
    }
    rows::trace_spans(STORE, &attributes.status, rows, Ok)
}

/// The base URL of the Tempo HTTP API. It starts with `http://` or `https://`, names a host,
/// and holds no user, password, query, or fragment, so no secret rides in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url(String);

#[cfg(feature = "tls")]
const URL_SCHEMES: &[&str] = &["http://", "https://"];
#[cfg(feature = "tls")]
const URL_RULE: &str = "Tempo URL must start with http:// or https://, name a host, \
     and hold no user, password, query, or fragment";
#[cfg(not(feature = "tls"))]
const URL_SCHEMES: &[&str] = &["http://"];
#[cfg(not(feature = "tls"))]
const URL_RULE: &str = "Tempo URL must start with http://, name a host, \
     and hold no user, password, query, or fragment: this build of revgate has no TLS support";

impl Url {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Url {
    type Err = &'static str;

    /// The error never repeats the value, which may hold a secret.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let host = URL_SCHEMES
            .iter()
            .find_map(|scheme| value.strip_prefix(scheme))
            .ok_or(URL_RULE)?;
        if host.is_empty() || host.starts_with('/') || value.contains(['@', '?', '#']) {
            return Err(URL_RULE);
        }
        Ok(Self(value.to_owned()))
    }
}

/// The client of one Tempo HTTP API. A search covers the `window` that ends now.
pub struct Client {
    agent: ureq::Agent,
    url: String,
    attributes: AttributeNames,
    window: Duration,
}

impl Client {
    pub fn new(
        url: &Url,
        ca_certificates: Option<&CaCertificates>,
        attributes: AttributeNames,
        window: Duration,
    ) -> Self {
        Self {
            agent: store::agent(ca_certificates),
            url: url.as_str().trim_end_matches('/').to_owned(),
            attributes,
            window,
        }
    }

    fn search(&self, search: &Search, timeout: Duration) -> Result<String, QueryError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let url = format!("{}/api/search", self.url);
        let request = self
            .agent
            .get(&url)
            .query("q", &search.traceql)
            .query("limit", search.limit.to_string())
            .query("spss", SPANS_PER_TRACE.to_string())
            .query(
                "start",
                now.saturating_sub(self.window.as_secs()).to_string(),
            )
            .query("end", (now + 1).to_string());
        store::get(STORE, &url, request, timeout)?
            .ok_or_else(|| QueryError::new(format!("Tempo answered 404 at {url}")))
    }
}

impl TraceStore for Client {
    fn name(&self) -> &'static str {
        STORE
    }

    fn spans(&self, query: &SpanQuery, timeout: Duration) -> Result<Vec<RoutedSpan>, QueryError> {
        let body = self.search(&query.tempo_search(&self.attributes), timeout)?;
        parse_spans(&self.attributes, &query.routes, query.durations, &body)
    }

    fn timed_spans(
        &self,
        query: &RevisionQuery,
        timeout: Duration,
    ) -> Result<Vec<TimedSpan>, QueryError> {
        let body = self.search(&query.tempo_search(&self.attributes), timeout)?;
        parse_timed_spans(&self.attributes, &body)
    }

    fn observed_spans(
        &self,
        query: &DoctorQuery,
        timeout: Duration,
    ) -> Result<ObservedSpans, QueryError> {
        let body = self.search(&query.tempo_search(&self.attributes), timeout)?;
        parse_observed_spans(&self.attributes, &body)
    }

    fn trace_spans(
        &self,
        query: &TraceQuery,
        timeout: Duration,
    ) -> Result<Vec<TraceSpan>, QueryError> {
        let url = format!("{}/api/v2/traces/{}", self.url, query.trace_id.as_str());
        let body = store::get(STORE, &url, self.agent.get(&url), timeout)?;
        parse_trace_spans(&self.attributes, body.as_deref())
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::domain::{Routes, SpanId, TraceId};
    use crate::trace::{Exception, SpanKind, SpanStatus};

    fn names() -> AttributeNames {
        AttributeNames::default()
    }

    fn span_query(routes: &[&str]) -> SpanQuery {
        SpanQuery {
            namespace: "demo".parse().unwrap(),
            deployment: "checkout".parse().unwrap(),
            run_id: "smoke-42".parse().unwrap(),
            routes: Routes::new(routes.iter().map(|r| r.parse().unwrap()).collect()).unwrap(),
            baseline: "64b8d95f77".parse().unwrap(),
            candidate: "75bc9649b6".parse().unwrap(),
            durations: DurationColumn::Skip,
        }
    }

    fn attribute(key: &str, value: serde_json::Value) -> serde_json::Value {
        json!({"key": key, "value": value})
    }

    fn found_span(
        span_id: &str,
        name: &str,
        attributes: Vec<serde_json::Value>,
    ) -> serde_json::Value {
        json!({
            "spanID": span_id,
            "name": name,
            "startTimeUnixNano": "1796216232725657000",
            "durationNanos": "5000",
            "attributes": attributes,
        })
    }

    fn found_trace(trace_id: &str, spans: Vec<serde_json::Value>) -> serde_json::Value {
        let matched = spans.len();
        let set = json!({"spans": spans, "matched": matched});
        json!({
            "traceID": trace_id,
            "rootServiceName": "checkout",
            "startTimeUnixNano": "1796216232725657000",
            "spanSet": set,
            "spanSets": [set],
        })
    }

    fn search(traces: Vec<serde_json::Value>) -> String {
        json!({"traces": traces, "metrics": {"completedJobs": 3, "totalJobs": 3}}).to_string()
    }

    fn served(revision: &str, status: serde_json::Value) -> Vec<serde_json::Value> {
        vec![
            attribute(
                "k8s.pod.label.pod-template-hash",
                json!({"stringValue": revision}),
            ),
            attribute("kind", json!({"stringValue": "server"})),
            attribute("http.response.status_code", status),
        ]
    }

    #[test]
    fn a_traceql_string_escapes_each_backslash_and_quote() {
        assert_eq!(string("GET /a\"b\\c"), "\"GET /a\\\"b\\\\c\"");
        assert_eq!(string(""), "\"\"");
    }

    #[test]
    fn the_compare_search_selects_server_spans_of_the_run_on_the_routes_of_the_two_revisions() {
        let search = span_query(&["GET /a", "POST /b\"\\"]).tempo_search(&names());
        assert_eq!(
            search.traceql,
            "{ kind = server && resource.\"k8s.namespace.name\" = \"demo\" \
             && resource.\"k8s.deployment.name\" = \"checkout\" \
             && span.\"revgate.run_id\" = \"smoke-42\" \
             && (name = \"GET /a\" || name = \"POST /b\\\"\\\\\") \
             && (resource.\"k8s.pod.label.pod-template-hash\" = \"64b8d95f77\" \
             || resource.\"k8s.pod.label.pod-template-hash\" = \"75bc9649b6\") } \
             | select(name, resource.\"k8s.pod.label.pod-template-hash\", \
             span.\"http.response.status_code\")"
        );
        assert_eq!(search.limit, SEARCH_LIMIT);
    }

    #[test]
    fn the_revisions_search_adds_the_run_and_the_route_only_when_given() {
        let bare = RevisionQuery {
            namespace: "demo".parse().unwrap(),
            deployment: "checkout".parse().unwrap(),
            run_id: None,
            route: None,
        };
        assert_eq!(
            bare.tempo_search(&names()).traceql,
            "{ kind = server && resource.\"k8s.namespace.name\" = \"demo\" \
             && resource.\"k8s.deployment.name\" = \"checkout\" \
             && resource.\"k8s.pod.label.pod-template-hash\" != nil } \
             | select(resource.\"k8s.pod.label.pod-template-hash\", \
             span.\"http.response.status_code\")"
        );
        let full = RevisionQuery {
            run_id: Some("r".parse().unwrap()),
            route: Some("GET /".parse().unwrap()),
            ..bare
        };
        let traceql = full.tempo_search(&names()).traceql;
        assert!(
            traceql.contains("!= nil && span.\"revgate.run_id\" = \"r\" && name = \"GET /\" }"),
            "{traceql}"
        );
    }

    #[test]
    fn the_doctor_search_asks_for_one_trace_past_the_limit_and_keeps_spans_without_a_run_id() {
        let query = DoctorQuery {
            namespace: "demo".parse().unwrap(),
            deployment: "checkout".parse().unwrap(),
            run_id: Some("r".parse().unwrap()),
            route: Some("GET /".parse().unwrap()),
        };
        let search = query.tempo_search(&names());
        assert_eq!(search.limit, DOCTOR_ROW_LIMIT + 1);
        assert!(
            search.traceql.ends_with(
                "= \"checkout\" && name = \"GET /\" \
                 && (span.\"revgate.run_id\" = \"r\" || span.\"revgate.run_id\" = nil) } \
                 | select(name, resource.\"k8s.pod.label.pod-template-hash\", \
                 span.\"revgate.run_id\", span.\"http.response.status_code\")"
            ),
            "{}",
            search.traceql
        );
        let bare = DoctorQuery {
            run_id: None,
            route: None,
            ..query
        };
        assert!(
            bare.tempo_search(&names())
                .traceql
                .contains("= \"checkout\" } | select(")
        );
    }

    #[test]
    fn compare_spans_get_back_the_leading_zeros_of_the_trace_id_and_read_the_duration() {
        let body = search(vec![found_trace(
            "a8df0ec13a159f8c7947fb64ccd8c",
            vec![found_span(
                "000120ca5ec8f2de",
                "GET /x",
                served("aaaa1111", json!({"intValue": "503"})),
            )],
        )]);
        let routes = Routes::new(vec!["GET /x".parse().unwrap()]).unwrap();
        let spans = parse_spans(&names(), &routes, DurationColumn::Read, &body).unwrap();
        assert_eq!(spans.len(), 1);
        let span = &spans[0].span;
        assert_eq!(
            span.trace_id,
            "000a8df0ec13a159f8c7947fb64ccd8c"
                .parse::<TraceId>()
                .unwrap()
        );
        assert_eq!(span.span_id, "000120ca5ec8f2de".parse::<SpanId>().unwrap());
        assert_eq!(span.revision.as_str(), "aaaa1111");
        assert_eq!(span.http_status.code(), 503);
        assert_eq!(span.duration_ns, Some(5000));
        let skipped = parse_spans(&names(), &routes, DurationColumn::Skip, &body).unwrap();
        assert_eq!(skipped[0].span.duration_ns, None);
    }

    #[test]
    fn a_status_that_tempo_cannot_select_is_missing_and_fails_the_compare() {
        let body = search(vec![found_trace(
            "1",
            vec![found_span(
                "0000000000000001",
                "GET /x",
                served("aaaa1111", json!({"stringValue": "nil"})),
            )],
        )]);
        let routes = Routes::new(vec!["GET /x".parse().unwrap()]).unwrap();
        let error = parse_spans(&names(), &routes, DurationColumn::Skip, &body).unwrap_err();
        assert!(
            error.to_string().contains("http.response.status_code"),
            "{error}"
        );
    }

    #[test]
    fn an_answer_with_as_many_traces_as_asked_for_may_be_cut_and_is_an_error() {
        let trace = |i: usize| {
            found_trace(
                &format!("{i:x}"),
                vec![found_span(
                    "0000000000000001",
                    "GET /x",
                    served("aaaa1111", json!({"intValue": "200"})),
                )],
            )
        };
        use std::fmt::Write as _;
        let template = trace(1).to_string();
        let (prefix, suffix) = template.split_once(r#""traceID":"1""#).unwrap();
        let mut body = String::from(r#"{"metrics":{"completedJobs":3,"totalJobs":3},"traces":["#);
        for i in 1..=SEARCH_LIMIT {
            if i > 1 {
                body.push(',');
            }
            write!(body, r#"{prefix}"traceID":"{i:x}"{suffix}"#).unwrap();
            if i == 16 {
                let expected = search((1..=i).map(trace).collect());
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&format!("{body}]}}")).unwrap(),
                    serde_json::from_str::<serde_json::Value>(&expected).unwrap()
                );
            }
            if i == SEARCH_LIMIT - 1 {
                body.push_str("]}");
                assert_eq!(
                    parse_timed_spans(&names(), &body).unwrap().len(),
                    SEARCH_LIMIT - 1
                );
                body.truncate(body.len() - 2);
            }
        }
        body.push_str("]}");
        let error = parse_timed_spans(&names(), &body).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Tempo returned 100000 traces, the most that revgate asks for, so the answer may be cut"
        );
    }

    #[test]
    fn a_trace_with_more_matching_spans_than_it_shows_is_cut_and_is_an_error() {
        let mut trace = found_trace(
            "51b95544efe5effb310fa72746951292",
            vec![found_span(
                "0000000000000001",
                "GET /b",
                served("bbbb2222", json!({"intValue": "200"})),
            )],
        );
        trace["spanSets"][0]["matched"] = json!(2);
        let error = parse_timed_spans(&names(), &search(vec![trace])).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Tempo returned 1 of the 2 matching spans of trace 51b95544efe5effb310fa72746951292, so the answer is cut"
        );
    }

    #[test]
    fn timed_spans_read_the_start_time_and_reject_an_answer_that_is_not_a_search() {
        let body = search(vec![found_trace(
            "2",
            vec![found_span(
                "0000000000000002",
                "GET /x",
                served("aaaa1111", json!({"intValue": "200"})),
            )],
        )]);
        let spans = parse_timed_spans(&names(), &body).unwrap();
        assert_eq!(
            spans[0].start_time,
            crate::domain::Timestamp::from_unix_nanos(1_796_216_232_725_657_000)
        );
        let error = parse_timed_spans(&names(), "{\"traces\": 1}").unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("Tempo response is not a search answer"),
            "{error}"
        );
    }

    #[test]
    fn doctor_reads_missing_attributes_as_observations_and_cuts_long_values() {
        let long_name = "n".repeat(600);
        let long_revision = "r".repeat(70);
        let body = search(vec![
            found_trace(
                "3",
                vec![found_span(
                    "0000000000000003",
                    "GET /c",
                    vec![attribute(
                        "http.response.status_code",
                        json!({"stringValue": "nil"}),
                    )],
                )],
            ),
            found_trace(
                "4",
                vec![found_span(
                    "0000000000000004",
                    &long_name,
                    vec![
                        attribute(
                            "k8s.pod.label.pod-template-hash",
                            json!({"stringValue": long_revision}),
                        ),
                        attribute("revgate.run_id", json!({"stringValue": "c"})),
                        attribute("http.response.status_code", json!({"intValue": "200"})),
                    ],
                )],
            ),
        ]);
        let observed = parse_observed_spans(&names(), &body).unwrap();
        assert!(!observed.truncated);
        let bare = observed
            .spans
            .iter()
            .find(|s| s.span_id == "0000000000000003".parse::<SpanId>().unwrap())
            .unwrap();
        assert_eq!(bare.name, "GET /c");
        assert_eq!(bare.revision, None);
        assert!(!bare.has_run_id);
        assert_eq!(bare.http_status, None);
        let full = observed
            .spans
            .iter()
            .find(|s| s.span_id == "0000000000000004".parse::<SpanId>().unwrap())
            .unwrap();
        assert_eq!(full.name.chars().count(), DOCTOR_NAME_CHARS);
        assert!(full.has_run_id);
        assert_eq!(full.http_status.map(|s| s.code()), Some(200));
    }

    #[test]
    fn a_run_id_that_tempo_shows_as_nil_is_missing() {
        let body = search(vec![found_trace(
            "6",
            vec![found_span(
                "0000000000000006",
                "GET /",
                vec![
                    attribute(
                        "k8s.pod.label.pod-template-hash",
                        json!({"stringValue": "aaaa1111"}),
                    ),
                    attribute("revgate.run_id", json!({"stringValue": "nil"})),
                    attribute("http.response.status_code", json!({"intValue": "200"})),
                ],
            )],
        )]);
        let observed = parse_observed_spans(&names(), &body).unwrap();
        assert!(!observed.spans[0].has_run_id);
    }

    #[test]
    fn a_doctor_answer_is_truncated_from_one_trace_past_the_limit() {
        let traces = |count: usize| {
            (0..count)
                .map(|i| {
                    found_trace(
                        &format!("{i:x}"),
                        vec![found_span(
                            &format!("{i:016x}"),
                            "GET /",
                            served("aaaa1111", json!({"intValue": "200"})),
                        )],
                    )
                })
                .collect::<Vec<_>>()
        };
        let full = parse_observed_spans(&names(), &search(traces(DOCTOR_ROW_LIMIT))).unwrap();
        assert!(!full.truncated);
        assert_eq!(full.spans.len(), DOCTOR_ROW_LIMIT);
        let past = parse_observed_spans(&names(), &search(traces(DOCTOR_ROW_LIMIT + 1))).unwrap();
        assert!(past.truncated);
        assert_eq!(past.spans.len(), DOCTOR_ROW_LIMIT);
    }

    #[test]
    fn a_cut_doctor_answer_is_truncated_and_not_an_error() {
        let mut trace = found_trace(
            "5",
            vec![found_span(
                "0000000000000005",
                "GET /",
                served("aaaa1111", json!({"intValue": "200"})),
            )],
        );
        trace["spanSets"][0]["matched"] = json!(3);
        let observed = parse_observed_spans(&names(), &search(vec![trace])).unwrap();
        assert!(observed.truncated);
        assert_eq!(observed.spans.len(), 1);
    }

    #[test]
    fn base64_ids_decode_to_lowercase_hexadecimal() {
        assert_eq!(
            base64_hex("AAqN8OwToVn4x5R/tkzNjA==").unwrap(),
            "000a8df0ec13a159f8c7947fb64ccd8c"
        );
        assert_eq!(base64_hex("/L5CldLODik=").unwrap(), "fcbe4295d2ce0e29");
        assert_eq!(base64_hex("AAEgyl7I8t4=").unwrap(), "000120ca5ec8f2de");
        assert_eq!(base64_hex("").unwrap(), "");
        for bad in ["AAE", "AA*=", "A===", "AAEgyl7I8t4"] {
            assert!(base64_hex(bad).is_err(), "{bad}");
        }
    }

    const TRACE: &str = r#"{"trace":{"resourceSpans":[{"resource":{"attributes":[{"key":"k8s.deployment.name","value":{"stringValue":"edge"}},{"key":"k8s.pod.label.pod-template-hash","value":{"stringValue":"aaaa1111"}},{"key":"k8s.namespace.name","value":{"stringValue":"demo"}},{"key":"service.name","value":{"stringValue":"checkout"}}]},"scopeSpans":[{"scope":{},"spans":[{"traceId":"AAqN8OwToVn4x5R/tkzNjA==","spanId":"AAEgyl7I8t4=","name":"GET /x","kind":"SPAN_KIND_SERVER","startTimeUnixNano":"1796216232725657000","endTimeUnixNano":"1796216232725662000","attributes":[{"key":"revgate.run_id","value":{"stringValue":"e"}},{"key":"http.response.status_code","value":{"intValue":"503"}}],"status":{}},{"traceId":"AAqN8OwToVn4x5R/tkzNjA==","spanId":"/L5CldLODik=","parentSpanId":"AAEgyl7I8t4=","name":"SELECT","kind":"SPAN_KIND_CLIENT","startTimeUnixNano":"1796216232725657000","endTimeUnixNano":"1796216232725658000","events":[{"timeUnixNano":"1796216232725657000","name":"exception","attributes":[{"key":"exception.type","value":{"stringValue":"IOError"}},{"key":"exception.message","value":{"stringValue":"disk"}}]}],"status":{"message":"boom","code":"STATUS_CODE_ERROR"}}]}]}]},"metrics":{"inspectedBytes":"27960"}}"#;

    #[test]
    fn a_trace_answer_gives_each_span_with_its_parent_status_and_exceptions() {
        let spans = parse_trace_spans(&names(), Some(TRACE)).unwrap();
        assert_eq!(spans.len(), 2);
        let root = spans
            .iter()
            .find(|s| s.span_id == "000120ca5ec8f2de".parse::<SpanId>().unwrap())
            .unwrap();
        assert_eq!(
            root.trace_id,
            "000a8df0ec13a159f8c7947fb64ccd8c"
                .parse::<TraceId>()
                .unwrap()
        );
        assert_eq!(root.parent_span_id, None);
        assert_eq!(root.kind, SpanKind::Server);
        assert_eq!(root.service.as_deref(), Some("checkout"));
        assert_eq!(root.duration_ns, 5000);
        assert_eq!(root.status, SpanStatus::Unset);
        assert_eq!(root.status_message, None);
        assert_eq!(root.http_status.map(|s| s.code()), Some(503));
        assert_eq!(root.revision.as_ref().map(|r| r.as_str()), Some("aaaa1111"));
        assert!(root.exceptions.is_empty());
        let child = spans
            .iter()
            .find(|s| s.span_id == "fcbe4295d2ce0e29".parse::<SpanId>().unwrap())
            .unwrap();
        assert_eq!(child.parent_span_id, Some(root.span_id.clone()));
        assert_eq!(child.kind, SpanKind::Client);
        assert_eq!(child.status, SpanStatus::Error);
        assert_eq!(child.status_message.as_deref(), Some("boom"));
        assert_eq!(child.http_status, None);
        assert_eq!(child.duration_ns, 1000);
        assert_eq!(
            child.exceptions,
            vec![Exception {
                type_name: Some("IOError".to_owned()),
                message: Some("disk".to_owned()),
            }]
        );
    }

    #[test]
    fn a_trace_that_tempo_does_not_hold_has_no_spans() {
        assert!(parse_trace_spans(&names(), None).unwrap().is_empty());
    }

    #[test]
    fn a_span_that_ends_before_it_starts_has_no_duration_and_a_bad_id_is_an_error() {
        let backwards = TRACE.replacen("1796216232725662000", "1796216232725650000", 1);
        let spans = parse_trace_spans(&names(), Some(&backwards)).unwrap();
        assert!(
            spans
                .iter()
                .any(|s| s.name == "GET /x" && s.duration_ns == 0)
        );
        let bad = TRACE.replacen("AAEgyl7I8t4=", "AAEgyl7I8t4", 1);
        let error = parse_trace_spans(&names(), Some(&bad)).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Tempo returned a span that revgate cannot read: an ID is not base64"
        );
        let error = parse_trace_spans(&names(), Some("{}")).unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("Tempo response is not a trace answer"),
            "{error}"
        );
    }
}
