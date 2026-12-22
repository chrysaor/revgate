//! The boundary to the HTTP interface of ClickHouse: the SQL that reads the table of the
//! OpenTelemetry Collector `clickhouse` exporter, the query parameters that carry every
//! value, the credentials in headers, and the rows of `FORMAT JSON`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::diagnosis::ObservedSpans;
use crate::domain::{AttributeName, AttributeNames, Identifier, RoutedSpan, Routes, TimedSpan};
use crate::rows::{self, Event, ObservedRow, RouteRow, TimedRow, TraceRow};
use crate::store::{
    self, CaCertificates, DoctorQuery, DurationColumn, QueryError, RevisionQuery, SpanQuery,
    TraceQuery, TraceStore,
};
use crate::trace::TraceSpan;

const STORE: &str = "ClickHouse";

/// The environment variable that holds the ClickHouse user.
pub const USER_VARIABLE: &str = "REVGATE_CLICKHOUSE_USER";
/// The environment variable that holds the ClickHouse password.
pub const PASSWORD_VARIABLE: &str = "REVGATE_CLICKHOUSE_PASSWORD";

/// The table of spans: `otel.otel_traces` unless the flags name another.
#[derive(Debug, Clone)]
pub struct Table {
    pub database: Identifier,
    pub table: Identifier,
}

/// A query for ClickHouse. The SQL is built from constant text alone, and every value
/// reaches the server as the query parameter `param_<name>` that the SQL names as
/// `{name:Type}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    pub sql: String,
    /// The `String` parameters.
    pub params: Vec<(&'static str, String)>,
    /// The `Array(String)` parameters.
    pub arrays: Vec<(&'static str, Vec<String>)>,
}

impl Statement {
    fn new(table: &Table, parts: &[&'static str]) -> Self {
        let mut sql = parts.concat();
        sql.push_str(" FORMAT JSON");
        Self {
            sql,
            params: vec![
                ("database", table.database.as_str().to_owned()),
                ("table", table.table.as_str().to_owned()),
            ],
            arrays: Vec::new(),
        }
    }

    fn with(mut self, name: &'static str, value: &str) -> Self {
        self.params.push((name, value.to_owned()));
        self
    }

    fn with_array<'a>(mut self, name: &'static str, values: impl Iterator<Item = &'a str>) -> Self {
        self.arrays
            .push((name, values.map(str::to_owned).collect()));
        self
    }

    /// Every parameter as its name and the value that ClickHouse reads back as the value
    /// given.
    fn encoded(&self) -> impl Iterator<Item = (&'static str, String)> + '_ {
        let params = self
            .params
            .iter()
            .map(|(name, value)| (*name, param_value(value)));
        let arrays = self
            .arrays
            .iter()
            .map(|(name, values)| (*name, array_param_value(values)));
        params.chain(arrays)
    }
}

/// ClickHouse reads the value of a query parameter in its escaped text format, where a
/// backslash starts an escape sequence. Doubling each backslash makes the value arrive as it
/// is.
pub fn param_value(value: &str) -> String {
    value.replace('\\', "\\\\")
}

/// ClickHouse reads the value of an `Array(String)` query parameter as an array literal, in
/// which each element is quoted and a backslash escapes the next character. Each element is
/// quoted with its backslashes and quotes escaped, and the value is not escaped again.
pub fn array_param_value(values: &[String]) -> String {
    let elements: Vec<String> = values
        .iter()
        .map(|value| format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'")))
        .collect();
    format!("[{}]", elements.join(","))
}

const COMPARE_SQL: &str = "SELECT TraceId AS trace_id, SpanId AS span_id, SpanName AS route, \
     ResourceAttributes[{revision_attribute:String}] AS revision, \
     SpanAttributes[{status_attribute:String}] AS http_status";

const DURATION_COLUMN: &str = ", Duration AS duration_ns";

const COMPARE_FILTER: &str = " \
     FROM {database:Identifier}.{table:Identifier} \
     WHERE SpanKind = 'Server' \
     AND SpanName IN {routes:Array(String)} \
     AND ResourceAttributes['k8s.namespace.name'] = {namespace:String} \
     AND ResourceAttributes['k8s.deployment.name'] = {deployment:String} \
     AND SpanAttributes[{run_id_attribute:String}] = {run_id:String} \
     AND ResourceAttributes[{revision_attribute:String}] IN ({baseline:String}, {candidate:String})";

const REVISIONS_SQL: &str = "SELECT TraceId AS trace_id, SpanId AS span_id, \
     ResourceAttributes[{revision_attribute:String}] AS revision, \
     SpanAttributes[{status_attribute:String}] AS http_status, \
     toUnixTimestamp64Nano(Timestamp) AS start_ns \
     FROM {database:Identifier}.{table:Identifier} \
     WHERE SpanKind = 'Server' \
     AND ResourceAttributes['k8s.namespace.name'] = {namespace:String} \
     AND ResourceAttributes['k8s.deployment.name'] = {deployment:String} \
     AND mapContains(ResourceAttributes, {revision_attribute:String})";

const DOCTOR_SQL: &str = "SELECT TraceId AS trace_id, SpanId AS span_id, \
     leftUTF8(SpanName, 513) AS name, \
     leftUTF8(ResourceAttributes[{revision_attribute:String}], 64) AS revision, \
     mapContains(SpanAttributes, {run_id_attribute:String}) AS has_run_id, \
     SpanAttributes[{status_attribute:String}] AS http_status \
     FROM {database:Identifier}.{table:Identifier} \
     WHERE SpanKind = 'Server' \
     AND ResourceAttributes['k8s.namespace.name'] = {namespace:String} \
     AND ResourceAttributes['k8s.deployment.name'] = {deployment:String}";

const TRACE_SQL: &str = "SELECT TraceId AS trace_id, SpanId AS span_id, \
     nullIf(ParentSpanId, '') AS parent_span_id, SpanName AS name, upper(SpanKind) AS kind, \
     if(mapContains(ResourceAttributes, 'service.name'), ResourceAttributes['service.name'], NULL) AS service, \
     toUnixTimestamp64Nano(Timestamp) AS start_ns, \
     if(Duration < 9223372036854775808, Duration, 0) AS duration_ns, \
     upper(StatusCode) AS status_code, nullIf(StatusMessage, '') AS status_message, \
     SpanAttributes[{status_attribute:String}] AS http_status, \
     if(mapContains(ResourceAttributes, {revision_attribute:String}), \
     ResourceAttributes[{revision_attribute:String}], NULL) AS revision, \
     arrayZip(Events.Name, Events.Attributes) AS events \
     FROM {database:Identifier}.{table:Identifier} \
     WHERE TraceId = {trace_id:String}";

const RUN_ID_FILTER: &str = " AND SpanAttributes[{run_id_attribute:String}] = {run_id:String}";
const ROUTE_FILTER: &str = " AND SpanName = {route:String}";
const NO_OR_SAME_RUN_ID_FILTER: &str = " AND (NOT mapContains(SpanAttributes, {run_id_attribute:String}) \
     OR SpanAttributes[{run_id_attribute:String}] = {run_id:String})";
const DOCTOR_ORDER: &str = " ORDER BY Timestamp DESC LIMIT 10001";

impl SpanQuery {
    /// The statement of this query for ClickHouse.
    pub fn clickhouse_sql(&self, table: &Table, attributes: &AttributeNames) -> Statement {
        let duration = match self.durations {
            DurationColumn::Skip => "",
            DurationColumn::Read => DURATION_COLUMN,
        };
        Statement::new(table, &[COMPARE_SQL, duration, COMPARE_FILTER])
            .with("revision_attribute", attributes.revision.as_str())
            .with("run_id_attribute", attributes.run_id.as_str())
            .with("status_attribute", attributes.status.as_str())
            .with("namespace", self.namespace.as_str())
            .with("deployment", self.deployment.as_str())
            .with("run_id", self.run_id.as_str())
            .with("baseline", self.baseline.as_str())
            .with("candidate", self.candidate.as_str())
            .with_array("routes", self.routes.as_slice().iter().map(|r| r.as_str()))
    }
}

impl RevisionQuery {
    /// The statement of this query for ClickHouse.
    pub fn clickhouse_sql(&self, table: &Table, attributes: &AttributeNames) -> Statement {
        let run_id = self.run_id.as_ref().map(|run_id| run_id.as_str());
        let route = self.route.as_ref().map(|route| route.as_str());
        let parts = [
            REVISIONS_SQL,
            run_id.map_or("", |_| RUN_ID_FILTER),
            route.map_or("", |_| ROUTE_FILTER),
        ];
        let statement = Statement::new(table, &parts)
            .with("revision_attribute", attributes.revision.as_str())
            .with("status_attribute", attributes.status.as_str())
            .with("namespace", self.namespace.as_str())
            .with("deployment", self.deployment.as_str());
        let statement = match run_id {
            Some(run_id) => statement
                .with("run_id_attribute", attributes.run_id.as_str())
                .with("run_id", run_id),
            None => statement,
        };
        match route {
            Some(route) => statement.with("route", route),
            None => statement,
        }
    }
}

impl DoctorQuery {
    /// The statement of this query for ClickHouse.
    pub fn clickhouse_sql(&self, table: &Table, attributes: &AttributeNames) -> Statement {
        let run_id = self.run_id.as_ref().map(|run_id| run_id.as_str());
        let route = self.route.as_ref().map(|route| route.as_str());
        let parts = [
            DOCTOR_SQL,
            route.map_or("", |_| ROUTE_FILTER),
            run_id.map_or("", |_| NO_OR_SAME_RUN_ID_FILTER),
            DOCTOR_ORDER,
        ];
        let statement = Statement::new(table, &parts)
            .with("revision_attribute", attributes.revision.as_str())
            .with("run_id_attribute", attributes.run_id.as_str())
            .with("status_attribute", attributes.status.as_str())
            .with("namespace", self.namespace.as_str())
            .with("deployment", self.deployment.as_str());
        let statement = match route {
            Some(route) => statement.with("route", route),
            None => statement,
        };
        match run_id {
            Some(run_id) => statement.with("run_id", run_id),
            None => statement,
        }
    }
}

impl TraceQuery {
    /// The statement of this query for ClickHouse.
    pub fn clickhouse_sql(&self, table: &Table, attributes: &AttributeNames) -> Statement {
        Statement::new(table, &[TRACE_SQL])
            .with("revision_attribute", attributes.revision.as_str())
            .with("status_attribute", attributes.status.as_str())
            .with("trace_id", self.trace_id.as_str())
    }
}

/// The body of a `FORMAT JSON` answer. Its other fields are the column types and the
/// statistics of the query.
#[derive(Deserialize)]
struct Answer<R> {
    data: Vec<R>,
    rows: usize,
    #[serde(default)]
    exception: Option<serde::de::IgnoredAny>,
}

fn decode_rows<R: DeserializeOwned>(body: &str) -> Result<Vec<R>, QueryError> {
    let answer = serde_json::from_str::<Answer<R>>(body).map_err(|e| {
        QueryError::new(format!(
            "ClickHouse response is not a JSON answer of span rows: line {}, column {}",
            e.line(),
            e.column()
        ))
    })?;
    if answer.exception.is_some() || answer.rows != answer.data.len() {
        return Err(QueryError::new(
            "ClickHouse returned incomplete span rows".into(),
        ));
    }
    Ok(answer.data)
}

/// Parses a `FORMAT JSON` answer of `SpanQuery::clickhouse_sql` with `rows::spans`.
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

/// Parses a `FORMAT JSON` answer of `RevisionQuery::clickhouse_sql` with `rows::timed_spans`.
pub fn parse_timed_spans(status: &AttributeName, body: &str) -> Result<Vec<TimedSpan>, QueryError> {
    rows::timed_spans(STORE, status, decode_rows::<TimedRow>(body)?)
}

/// Parses a `FORMAT JSON` answer of `DoctorQuery::clickhouse_sql` with `rows::observed_spans`.
pub fn parse_observed_spans(body: &str) -> Result<ObservedSpans, QueryError> {
    rows::observed_spans(STORE, decode_rows::<ObservedRow>(body)?)
}

/// The exporter stores the events of a span as arrays of names and of attribute maps, which
/// `arrayZip` pairs into one array of `[name, attributes]`. Every attribute value is text.
type Events = Vec<(String, BTreeMap<String, String>)>;

fn events(events: Events) -> Result<Vec<Event>, String> {
    Ok(events
        .into_iter()
        .map(|(name, attributes)| Event {
            name: Some(name),
            attributes: attributes
                .into_iter()
                .map(|(key, value)| (key, serde_json::Value::String(value)))
                .collect(),
        })
        .collect())
}

/// Parses a `FORMAT JSON` answer of `TraceQuery::clickhouse_sql` with `rows::trace_spans`.
pub fn parse_trace_spans(status: &AttributeName, body: &str) -> Result<Vec<TraceSpan>, QueryError> {
    rows::trace_spans(
        STORE,
        status,
        decode_rows::<TraceRow<Events>>(body)?,
        events,
    )
}

/// The base URL of the ClickHouse HTTP interface. It starts with `http://` or `https://`,
/// names a host, and holds no user, password, query, or fragment, so no secret rides in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url(String);

#[cfg(feature = "tls")]
const URL_SCHEMES: &[&str] = &["http://", "https://"];
#[cfg(feature = "tls")]
const URL_RULE: &str = "ClickHouse URL must start with http:// or https://, name a host, \
     and hold no user, password, query, or fragment";
#[cfg(not(feature = "tls"))]
const URL_SCHEMES: &[&str] = &["http://"];
#[cfg(not(feature = "tls"))]
const URL_RULE: &str = "ClickHouse URL must start with http://, name a host, \
     and hold no user, password, query, or fragment: this build of revgate has no TLS support";

impl Url {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Url {
    type Err = &'static str;

    /// The error never repeats the value, which may hold a password.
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

/// The user and the password for ClickHouse, from `REVGATE_CLICKHOUSE_USER` and
/// `REVGATE_CLICKHOUSE_PASSWORD`. An unset or empty variable sends no header, and ClickHouse
/// then uses its `default` user or an empty password. `Debug` hides both values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Login {
    user: Option<String>,
    password: Option<String>,
}

impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = |value: &Option<String>| if value.is_some() { "set" } else { "unset" };
        f.debug_struct("Login")
            .field("user", &shown(&self.user))
            .field("password", &shown(&self.password))
            .finish()
    }
}

fn credential(name: &str, value: Option<OsString>) -> Result<Option<String>, String> {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let text = value
        .into_string()
        .map_err(|_| format!("{name} is not UTF-8"))?;
    if text.chars().any(char::is_control) {
        return Err(format!("{name} must not contain control characters"));
    }
    Ok(Some(text))
}

impl Login {
    /// Takes the values of the two variables. A value that is not UTF-8 or holds a control
    /// character is an error that names the variable and not its value.
    pub fn new(user: Option<OsString>, password: Option<OsString>) -> Result<Self, String> {
        Ok(Self {
            user: credential(USER_VARIABLE, user)?,
            password: credential(PASSWORD_VARIABLE, password)?,
        })
    }

    /// Reads the two variables of the process.
    pub fn from_env() -> Result<Self, String> {
        Self::new(
            std::env::var_os(USER_VARIABLE),
            std::env::var_os(PASSWORD_VARIABLE),
        )
    }
}

/// The client of one ClickHouse HTTP interface, and the attributes of its spans that hold
/// what revgate reads.
pub struct Client {
    agent: ureq::Agent,
    url: String,
    table: Table,
    attributes: AttributeNames,
    login: Login,
}

impl Client {
    pub fn new(
        url: &Url,
        ca_certificates: Option<&CaCertificates>,
        table: Table,
        attributes: AttributeNames,
        login: Login,
    ) -> Self {
        Self {
            agent: store::agent(ca_certificates),
            url: format!("{}/", url.as_str().trim_end_matches('/')),
            table,
            attributes,
            login,
        }
    }

    /// Sends the SQL as the body of a POST, the values as `param_<name>`, and the
    /// credentials as `X-ClickHouse-User` and `X-ClickHouse-Key`.
    fn post(&self, statement: Statement, timeout: Duration) -> Result<String, QueryError> {
        store::send(
            STORE,
            &self.url,
            self.request(&statement),
            &statement.sql,
            timeout,
        )
    }
    fn request(&self, statement: &Statement) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
        let mut request = self
            .agent
            .post(&self.url)
            .content_type("text/plain; charset=utf-8");
        for (name, value) in statement.encoded() {
            request = request.query(format!("param_{name}"), value);
        }
        if let Some(user) = &self.login.user {
            request = request.header("X-ClickHouse-User", user);
        }
        if let Some(password) = &self.login.password {
            request = request.header("X-ClickHouse-Key", password);
        }
        request
    }
    pub(crate) fn snapshots(
        &self,
        q: &store::LiveQuery,
        timeout: Duration,
        histogram: bool,
    ) -> Result<Vec<crate::aligned::Series>, QueryError> {
        #[derive(Deserialize)]
        struct Snapshot {
            points: Vec<(f64, String)>,
            #[serde(flatten)]
            metric: crate::aligned::Labels,
        }
        #[derive(Deserialize)]
        struct Response {
            data: Vec<Snapshot>,
            rows: usize,
            #[serde(default, rename = "exception")]
            failure: Option<String>,
        }
        let bad = || QueryError::new("ClickHouse metrics query failed".into());
        let metrics = if histogram {
            "AND metric IN ('http_requests_total','http_request_duration_seconds_bucket','http_request_duration_seconds_count') "
        } else {
            "AND metric='http_requests_total' "
        };
        let parts = [
            "SELECT metric AS __name__, namespace, deployment, revision, pod_uid, method, route, status, nullIf(m.le,'') AS le, ",
            "arraySort(groupArray((toFloat64(ts),toString(value)))) AS points ",
            "FROM {database:Identifier}.{table:Identifier} AS m WHERE namespace={namespace:String} AND deployment={deployment:String} ",
            "AND revision IN ({baseline:String},{candidate:String}) AND concat(method,' ',route) IN {routes:Array(String)} ",
            "AND ts BETWEEN {start:Int64} AND {end:Int64} ",
            metrics,
            "GROUP BY metric, namespace, deployment, revision, pod_uid, method, route, status, m.le LIMIT 4097 ",
            "SETTINGS skip_unavailable_shards=0, result_overflow_mode='throw', read_overflow_mode='throw', group_by_overflow_mode='throw', timeout_overflow_mode='throw'",
        ];
        let statement = Statement::new(&self.table, &parts)
            .with("namespace", q.namespace.as_str())
            .with("deployment", q.deployment.as_str())
            .with("baseline", q.baseline.as_str())
            .with("candidate", q.candidate.as_str())
            .with(
                "start",
                &(q.window.start().unix_nanos() / 1_000_000_000).to_string(),
            )
            .with(
                "end",
                &(q.window.end().unix_nanos() / 1_000_000_000).to_string(),
            )
            .with_array("routes", q.routes.as_slice().iter().map(|r| r.as_str()));
        let mut response = self
            .request(&statement)
            .query("wait_end_of_query", "1")
            .config()
            .max_redirects(0)
            .timeout_global(Some(timeout))
            .build()
            .send(&statement.sql)
            .map_err(|_| bad())?;
        if response.status().as_u16() != 200
            || response
                .headers()
                .contains_key("X-ClickHouse-Exception-Code")
        {
            return Err(bad());
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(16 * 1024 * 1024)
            .read_to_vec()
            .map_err(|_| bad())?;
        let answer: Response = serde_json::from_slice(&bytes).map_err(|_| bad())?;
        if answer.failure.is_some() || answer.rows != answer.data.len() || answer.rows > 4096 {
            return Err(bad());
        }
        Ok(answer
            .data
            .into_iter()
            .map(|row| crate::aligned::Series {
                metric: row.metric,
                values: row.points,
            })
            .collect())
    }
}

impl TraceStore for Client {
    fn name(&self) -> &'static str {
        STORE
    }

    fn spans(&self, query: &SpanQuery, timeout: Duration) -> Result<Vec<RoutedSpan>, QueryError> {
        let body = self.post(query.clickhouse_sql(&self.table, &self.attributes), timeout)?;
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
        let body = self.post(query.clickhouse_sql(&self.table, &self.attributes), timeout)?;
        parse_timed_spans(&self.attributes.status, &body)
    }

    fn observed_spans(
        &self,
        query: &DoctorQuery,
        timeout: Duration,
    ) -> Result<ObservedSpans, QueryError> {
        parse_observed_spans(
            &self.post(query.clickhouse_sql(&self.table, &self.attributes), timeout)?,
        )
    }

    fn trace_spans(
        &self,
        query: &TraceQuery,
        timeout: Duration,
    ) -> Result<Vec<TraceSpan>, QueryError> {
        let body = self.post(query.clickhouse_sql(&self.table, &self.attributes), timeout)?;
        parse_trace_spans(&self.attributes.status, &body)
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
    use std::os::unix::ffi::OsStringExt;

    use serde_json::json;

    use super::*;
    use crate::domain::{Routes, SpanId, TraceId};
    use crate::store::DOCTOR_ROW_LIMIT;
    use crate::trace::{Exception, SpanKind, SpanStatus};

    fn table() -> Table {
        Table {
            database: "otel".parse().unwrap(),
            table: "otel_traces".parse().unwrap(),
        }
    }

    fn answer(rows: serde_json::Value) -> String {
        json!({"meta": [], "data": rows, "rows": rows.as_array().unwrap().len()}).to_string()
    }

    fn doctor_query(run_id: Option<&str>, route: Option<&str>) -> DoctorQuery {
        DoctorQuery {
            namespace: "demo".parse().unwrap(),
            deployment: "checkout".parse().unwrap(),
            run_id: run_id.map(|r| r.parse().unwrap()),
            route: route.map(|r| r.parse().unwrap()),
        }
    }

    #[test]
    fn a_parameter_value_doubles_each_backslash_and_keeps_every_other_character() {
        assert_eq!(
            param_value("GET /o'b\\r\\N\t\"+"),
            "GET /o'b\\\\r\\\\N\t\"+"
        );
        assert_eq!(param_value(""), "");
    }

    #[test]
    fn the_doctor_sql_reads_one_row_past_the_limit_and_one_character_past_each_bound() {
        let sql = doctor_query(None, None)
            .clickhouse_sql(&table(), &AttributeNames::default())
            .sql;
        assert!(sql.contains(&format!("LIMIT {} FORMAT JSON", DOCTOR_ROW_LIMIT + 1)));
        assert!(sql.contains("leftUTF8(SpanName, 513)"));
        assert!(sql.contains("[{revision_attribute:String}], 64)"));
    }

    #[test]
    fn the_doctor_filters_follow_the_where_clause_and_come_before_the_order() {
        let statement = doctor_query(Some("smoke-42"), Some("GET /"))
            .clickhouse_sql(&table(), &AttributeNames::default());
        let sql = &statement.sql;
        let route = sql.find(ROUTE_FILTER).unwrap();
        let run_id = sql.find(NO_OR_SAME_RUN_ID_FILTER).unwrap();
        assert!(sql.find("k8s.deployment.name").unwrap() < route);
        assert!(route < run_id);
        assert!(run_id < sql.find(DOCTOR_ORDER).unwrap());
        assert_eq!(
            &statement.params[7..],
            [
                ("route", "GET /".to_owned()),
                ("run_id", "smoke-42".to_owned())
            ]
        );
    }

    #[test]
    fn a_url_starts_with_http_or_https_and_names_a_host_without_secrets() {
        for url in [
            "http://127.0.0.1:8123",
            "http://clickhouse",
            "http://clickhouse:8123/",
            "http://proxy/clickhouse",
            "https://clickhouse.example:8443",
        ] {
            assert_eq!(url.parse::<Url>().unwrap().as_str(), url);
        }
        for url in [
            "",
            "http://",
            "https://",
            "http:///path",
            "clickhouse:8123",
            "ftp://clickhouse",
            "HTTP://clickhouse",
            "http://user:secret@clickhouse",
            "http://secret@clickhouse",
            "http://clickhouse/?password=secret",
            "http://clickhouse/#secret",
            "http://clickhouse/a@b",
        ] {
            let error = url.parse::<Url>().unwrap_err();
            assert_eq!(error, URL_RULE, "{url}");
        }
    }

    #[test]
    fn a_client_queries_the_root_path_of_the_url() {
        for url in ["http://clickhouse:8123", "http://clickhouse:8123/"] {
            let client = Client::new(
                &url.parse().unwrap(),
                None,
                table(),
                AttributeNames::default(),
                Login::default(),
            );
            assert_eq!(client.url, "http://clickhouse:8123/");
        }
    }

    #[test]
    fn a_login_takes_the_values_and_an_empty_or_missing_value_is_none() {
        let login = Login::new(Some("reader".into()), Some("p w".into())).unwrap();
        assert_eq!(login.user.as_deref(), Some("reader"));
        assert_eq!(login.password.as_deref(), Some("p w"));
        assert_eq!(Login::new(Some("".into()), None).unwrap(), Login::default());
    }

    #[test]
    fn a_login_value_that_is_not_utf_8_or_holds_a_control_character_names_only_its_variable() {
        let not_utf_8 = OsString::from_vec(vec![b's', 0xff]);
        assert_eq!(
            Login::new(None, Some(not_utf_8)).unwrap_err(),
            "REVGATE_CLICKHOUSE_PASSWORD is not UTF-8"
        );
        assert_eq!(
            Login::new(Some("secret\n".into()), None).unwrap_err(),
            "REVGATE_CLICKHOUSE_USER must not contain control characters"
        );
        assert_eq!(
            Login::new(None, Some("secret\u{85}".into())).unwrap_err(),
            "REVGATE_CLICKHOUSE_PASSWORD must not contain control characters"
        );
    }

    #[test]
    fn the_debug_form_of_a_login_shows_which_values_are_set_and_neither_value() {
        let login = Login::new(Some("reader".into()), Some("secret".into())).unwrap();
        assert_eq!(
            format!("{login:?}"),
            "Login { user: \"set\", password: \"set\" }"
        );
        assert_eq!(
            format!("{:?}", Login::default()),
            "Login { user: \"unset\", password: \"unset\" }"
        );
    }

    fn routes() -> Routes {
        Routes::new(vec!["GET /".parse().unwrap(), "POST /".parse().unwrap()]).unwrap()
    }

    #[test]
    fn the_rows_are_the_data_of_the_answer() {
        let body = answer(json!([{
            "trace_id": "A".repeat(32), "span_id": "1".repeat(16), "route": "POST /",
            "revision": "rev", "http_status": "503"
        }]));
        let spans = parse_spans(
            &AttributeNames::default().status,
            &routes(),
            DurationColumn::Skip,
            &body,
        )
        .unwrap();
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].route.as_str(), "POST /");
        assert_eq!(spans[0].span.trace_id.as_str(), "a".repeat(32));
        assert_eq!(spans[0].span.http_status.code(), 503);
    }

    #[test]
    fn an_array_parameter_quotes_each_value_and_escapes_its_quotes_and_backslashes() {
        let values = ["GET /o'b\\N\\", "a,b]", ""].map(str::to_owned);
        assert_eq!(
            array_param_value(&values),
            "['GET /o\\'b\\\\N\\\\','a,b]','']"
        );
        assert_eq!(array_param_value(&[]), "[]");
    }

    #[test]
    fn the_compare_sql_names_every_route_in_one_array_parameter() {
        let query = SpanQuery {
            namespace: "demo".parse().unwrap(),
            deployment: "checkout".parse().unwrap(),
            run_id: "smoke-42".parse().unwrap(),
            routes: routes(),
            baseline: "aaaaaaaaaa".parse().unwrap(),
            candidate: "bbbbbbbbbb".parse().unwrap(),
            durations: DurationColumn::Skip,
        };
        let statement = query.clickhouse_sql(&table(), &AttributeNames::default());
        assert!(statement.sql.contains("SpanName AS route"));
        assert!(
            statement
                .sql
                .contains(" AND SpanName IN {routes:Array(String)} AND ")
        );
        assert_eq!(
            statement.arrays,
            [("routes", vec!["GET /".to_owned(), "POST /".to_owned()])]
        );
        let encoded: Vec<(&str, String)> = statement.encoded().collect();
        assert_eq!(
            encoded.last(),
            Some(&("routes", "['GET /','POST /']".to_owned()))
        );
    }

    #[test]
    fn an_answer_that_is_not_an_object_with_data_is_an_error_that_names_clickhouse() {
        for body in ["[]", "{}", "not json", "{\"data\": {}}"] {
            let error = parse_spans(
                &AttributeNames::default().status,
                &routes(),
                DurationColumn::Skip,
                body,
            )
            .unwrap_err()
            .to_string();
            assert!(
                error.starts_with("ClickHouse response is not a JSON answer of span rows: "),
                "{error}"
            );
        }
    }

    #[test]
    fn a_doctor_row_counts_the_run_id_from_map_contains() {
        let row = |has_run_id: u8| {
            json!({
                "trace_id": "a".repeat(32), "span_id": "1".repeat(16), "name": "GET /",
                "revision": "", "has_run_id": has_run_id, "http_status": ""
            })
        };
        let spans = parse_observed_spans(&answer(json!([row(1)]))).unwrap();
        assert!(spans.spans[0].has_run_id);
        assert_eq!(spans.spans[0].revision, None);
        assert_eq!(spans.spans[0].http_status, None);
        let spans = parse_observed_spans(&answer(json!([row(0)]))).unwrap();
        assert!(!spans.spans[0].has_run_id);
    }

    #[test]
    fn the_events_of_a_trace_row_are_pairs_of_a_name_and_text_attributes() {
        let body = answer(json!([{
            "trace_id": "a".repeat(32), "span_id": "1".repeat(16), "parent_span_id": null,
            "name": "GET /", "kind": "SERVER", "service": "checkout", "start_ns": 7,
            "duration_ns": 3, "status_code": "ERROR", "status_message": null,
            "http_status": "500", "revision": "rev",
            "events": [
                ["exception", {"exception.type": "E", "exception.message": "42"}],
                ["", {"exception.message": "not an exception"}],
                ["exception", {}],
            ],
        }]));
        let spans = parse_trace_spans(&AttributeNames::default().status, &body).unwrap();
        assert_eq!(spans.len(), 1);
        let span = &spans[0];
        assert_eq!(span.trace_id, "a".repeat(32).parse::<TraceId>().unwrap());
        assert_eq!(span.span_id, "1".repeat(16).parse::<SpanId>().unwrap());
        assert_eq!(span.kind, SpanKind::Server);
        assert_eq!(span.status, SpanStatus::Error);
        assert_eq!(
            span.exceptions,
            vec![
                Exception {
                    type_name: Some("E".to_owned()),
                    message: Some("42".to_owned())
                },
                Exception {
                    type_name: None,
                    message: None
                },
            ]
        );
    }

    #[test]
    fn events_that_are_not_pairs_of_a_name_and_text_attributes_are_an_error() {
        for events in [
            json!(null),
            json!("[]"),
            json!([["exception"]]),
            json!([["exception", {"exception.message": 42}]]),
        ] {
            let body = answer(json!([{
                "trace_id": "a".repeat(32), "span_id": "1".repeat(16), "parent_span_id": null,
                "name": "GET /", "kind": "SERVER", "service": null, "start_ns": 7,
                "duration_ns": 3, "status_code": "UNSET", "status_message": null,
                "http_status": "", "revision": null, "events": events,
            }]));
            assert!(
                parse_trace_spans(&AttributeNames::default().status, &body).is_err(),
                "{body}"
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

    use proptest::prelude::*;
    use proptest::test_runner::Config;

    use super::*;
    use crate::domain::{Route, Routes, TraceId};

    fn config() -> Config {
        Config {
            failure_persistence: None,
            ..Config::default()
        }
    }

    fn token<T: FromStr<Err = String> + fmt::Debug>() -> impl Strategy<Value = T> {
        "[A-Za-z0-9._-]{1,63}".prop_map(|s| s.parse().unwrap())
    }

    fn identifier() -> impl Strategy<Value = Identifier> {
        "[A-Za-z0-9_]{1,40}".prop_map(|s| s.parse().unwrap())
    }

    fn route() -> impl Strategy<Value = Route> {
        prop_oneof![
            any::<String>(),
            "[ -~]{1,40}",
            "('|\\\\|N|,|\\[|\\]|[a-z /{}]){1,20}"
        ]
        .prop_filter_map("not a route", |s| s.parse().ok())
    }

    fn table() -> impl Strategy<Value = Table> {
        (identifier(), identifier()).prop_map(|(database, table)| Table { database, table })
    }

    fn attribute_names() -> impl Strategy<Value = AttributeNames> {
        let name = || "[A-Za-z0-9./_-]{1,40}".prop_map(|s| s.parse::<AttributeName>().unwrap());
        (name(), name(), name()).prop_map(|(revision, run_id, status)| AttributeNames {
            revision,
            run_id,
            status,
        })
    }

    fn store() -> impl Strategy<Value = (Table, AttributeNames)> {
        (table(), attribute_names())
    }

    fn routes() -> impl Strategy<Value = Routes> {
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

    /// Reads an array literal of quoted strings as ClickHouse reads an `Array(String)`
    /// parameter: a backslash in a quoted string escapes the next character.
    fn read_array(text: &str) -> Option<Vec<String>> {
        let mut chars = text
            .strip_prefix('[')?
            .strip_suffix(']')?
            .chars()
            .peekable();
        let mut values = Vec::new();
        while chars.peek().is_some() {
            if !values.is_empty() && chars.next()? != ',' {
                return None;
            }
            if chars.next()? != '\'' {
                return None;
            }
            let mut value = String::new();
            loop {
                match chars.next()? {
                    '\\' => value.push(chars.next()?),
                    '\'' => break,
                    other => value.push(other),
                }
            }
            values.push(value);
        }
        Some(values)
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

    fn doctor_query() -> impl Strategy<Value = DoctorQuery> {
        revision_query().prop_map(|q| DoctorQuery {
            namespace: q.namespace,
            deployment: q.deployment,
            run_id: q.run_id,
            route: q.route,
        })
    }

    fn trace_query() -> impl Strategy<Value = TraceQuery> {
        any::<u128>().prop_map(|id| TraceQuery {
            trace_id: TraceId::from(id),
        })
    }

    fn statements() -> impl Strategy<Value = (Statement, Statement)> {
        prop_oneof![
            (span_query(), store(), store()).prop_map(|(q, (a, x), (b, y))| (
                q.clickhouse_sql(&a, &x),
                q.clickhouse_sql(&b, &y)
            )),
            (revision_query(), store(), store()).prop_map(|(q, (a, x), (b, y))| (
                q.clickhouse_sql(&a, &x),
                q.clickhouse_sql(&b, &y)
            )),
            (doctor_query(), store(), store()).prop_map(|(q, (a, x), (b, y))| (
                q.clickhouse_sql(&a, &x),
                q.clickhouse_sql(&b, &y)
            )),
            (trace_query(), store(), store()).prop_map(|(q, (a, x), (b, y))| (
                q.clickhouse_sql(&a, &x),
                q.clickhouse_sql(&b, &y)
            )),
        ]
    }

    fn login_value() -> impl Strategy<Value = String> {
        prop_oneof![
            any::<String>(),
            "\\PC{0,12}[\\x00-\\x1f\\x7f-\\x9f]\\PC{0,12}"
        ]
    }

    fn placeholders(sql: &str) -> BTreeSet<String> {
        sql.split('{')
            .skip(1)
            .filter_map(|part| part.split_once(':').map(|(name, _)| name.to_owned()))
            .collect()
    }

    fn unescape(value: &str) -> String {
        value.replace("\\\\", "\\")
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn a_parameter_value_reads_back_as_the_value(value in any::<String>()) {
            prop_assert_eq!(unescape(&param_value(&value)), value.clone());
            prop_assert!(
                param_value(&value).split("\\\\").all(|part| !part.contains('\\'))
            );
        }

        #[test]
        fn an_array_parameter_reads_back_as_the_values(
            values in proptest::collection::vec(prop_oneof![any::<String>(), "('|\\\\|N|,|\\[|\\]|[a-z ]){0,12}"], 0..6),
        ) {
            prop_assert_eq!(read_array(&array_param_value(&values)), Some(values));
        }

        #[test]
        fn every_placeholder_has_one_parameter_and_no_value_is_in_the_sql(
            (statement, _) in statements(),
        ) {
            let names: Vec<&str> = statement
                .params
                .iter()
                .map(|(name, _)| *name)
                .chain(statement.arrays.iter().map(|(name, _)| *name))
                .collect();
            let unique: BTreeSet<String> = names.iter().map(|n| (*n).to_owned()).collect();
            prop_assert_eq!(unique.len(), names.len());
            prop_assert_eq!(placeholders(&statement.sql), unique);
            prop_assert!(statement.sql.ends_with(" FORMAT JSON"));
        }

        #[test]
        fn the_sql_of_a_query_is_the_same_text_for_any_table_and_any_attribute_names(
            (one, other) in statements(),
        ) {
            prop_assert_eq!(&one.sql, &other.sql);
            let names = |s: &Statement| s.params.iter().map(|(name, _)| *name).collect::<Vec<_>>();
            prop_assert_eq!(names(&one), names(&other));
            let store = ["database", "table", "revision_attribute", "run_id_attribute", "status_attribute"];
            let values = |s: &Statement| {
                s.params.iter().filter(|(name, _)| !store.contains(name)).cloned().collect::<Vec<_>>()
            };
            prop_assert_eq!(values(&one), values(&other));
        }

        #[test]
        fn the_sql_of_compare_is_one_text_for_every_value(
            a in span_query(), b in span_query(), (t, n) in store(),
        ) {
            let b = SpanQuery { durations: a.durations, ..b };
            let (one, other) = (a.clickhouse_sql(&t, &n), b.clickhouse_sql(&t, &n));
            prop_assert_eq!(&one.sql, &other.sql);
            prop_assert_eq!(
                one.params,
                vec![
                    ("database", t.database.as_str().to_owned()),
                    ("table", t.table.as_str().to_owned()),
                    ("revision_attribute", n.revision.as_str().to_owned()),
                    ("run_id_attribute", n.run_id.as_str().to_owned()),
                    ("status_attribute", n.status.as_str().to_owned()),
                    ("namespace", a.namespace.as_str().to_owned()),
                    ("deployment", a.deployment.as_str().to_owned()),
                    ("run_id", a.run_id.as_str().to_owned()),
                    ("baseline", a.baseline.as_str().to_owned()),
                    ("candidate", a.candidate.as_str().to_owned()),
                ]
            );
            prop_assert_eq!(
                one.arrays,
                vec![(
                    "routes",
                    a.routes.as_slice().iter().map(|r| r.as_str().to_owned()).collect::<Vec<_>>(),
                )]
            );
        }

        #[test]
        fn the_sql_of_revisions_depends_only_on_which_filters_are_given(
            a in revision_query(), b in revision_query(), (t, n) in store(),
        ) {
            let (one, other) = (a.clickhouse_sql(&t, &n), b.clickhouse_sql(&t, &n));
            let same_filters = a.run_id.is_some() == b.run_id.is_some()
                && a.route.is_some() == b.route.is_some();
            prop_assert_eq!(one.sql == other.sql, same_filters);
            let mut expected = vec![
                ("database", t.database.as_str().to_owned()),
                ("table", t.table.as_str().to_owned()),
                ("revision_attribute", n.revision.as_str().to_owned()),
                ("status_attribute", n.status.as_str().to_owned()),
                ("namespace", a.namespace.as_str().to_owned()),
                ("deployment", a.deployment.as_str().to_owned()),
            ];
            if let Some(run_id) = &a.run_id {
                expected.push(("run_id_attribute", n.run_id.as_str().to_owned()));
                expected.push(("run_id", run_id.as_str().to_owned()));
            }
            expected.extend(a.route.as_ref().map(|r| ("route", r.as_str().to_owned())));
            prop_assert_eq!(one.params, expected);
        }

        #[test]
        fn the_sql_of_doctor_depends_only_on_which_filters_are_given(
            a in doctor_query(), b in doctor_query(), (t, n) in store(),
        ) {
            let (one, other) = (a.clickhouse_sql(&t, &n), b.clickhouse_sql(&t, &n));
            let same_filters = a.run_id.is_some() == b.run_id.is_some()
                && a.route.is_some() == b.route.is_some();
            prop_assert_eq!(one.sql == other.sql, same_filters);
            prop_assert_eq!(one.sql.contains(ROUTE_FILTER), a.route.is_some());
            prop_assert_eq!(one.sql.contains(NO_OR_SAME_RUN_ID_FILTER), a.run_id.is_some());
            let order = format!("{DOCTOR_ORDER} FORMAT JSON");
            prop_assert!(one.sql.ends_with(&order));
        }

        #[test]
        fn the_sql_of_trace_carries_the_trace_id_as_a_parameter(
            q in trace_query(), (t, n) in store(),
        ) {
            let statement = q.clickhouse_sql(&t, &n);
            let sql = format!("{TRACE_SQL} FORMAT JSON");
            prop_assert_eq!(&statement.sql, &sql);
            prop_assert_eq!(
                statement.params.last(),
                Some(&("trace_id", q.trace_id.as_str().to_owned()))
            );
        }

        #[test]
        fn a_url_error_never_repeats_the_url(url in any::<String>()) {
            if let Err(error) = url.parse::<Url>() {
                prop_assert_eq!(error, URL_RULE);
            }
        }

        #[test]
        fn an_accepted_url_has_no_user_query_or_fragment(url in "(https?://)?[a-z@?#:/.]{0,12}") {
            if let Ok(parsed) = url.parse::<Url>() {
                prop_assert!(!parsed.as_str().contains(['@', '?', '#']));
                prop_assert!(URL_SCHEMES.iter().any(|s| parsed.as_str().starts_with(s)));
            }
        }

        #[test]
        fn a_login_error_never_repeats_the_value(user in login_value(), password in login_value()) {
            if let Err(error) = Login::new(Some(user.clone().into()), Some(password.clone().into())) {
                for value in [&user, &password] {
                    if value.chars().count() > 3 {
                        prop_assert!(!error.contains(value.as_str()));
                    }
                }
            }
        }

        #[test]
        fn parse_trace_spans_never_panics_on_any_text(body in any::<String>(), durations in durations()) {
            let _ = parse_trace_spans(&AttributeNames::default().status, &body);
            let routes = Routes::new(vec!["GET /".parse().unwrap()]).unwrap();
            let _ = parse_spans(&AttributeNames::default().status, &routes, durations, &body);
            let _ = parse_timed_spans(&AttributeNames::default().status, &body);
            let _ = parse_observed_spans(&body);
        }
    }
}
