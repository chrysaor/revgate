use revgate::domain::{DeploymentName, Namespace, Revision, Route};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    process::ExitCode,
};

const CAP: usize = 8 * 1024 * 1024;
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    plan: Plan,
    export: Export,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    source: String,
    namespace: String,
    deployment: String,
    baseline: String,
    candidate: String,
    baseline_pods: Vec<String>,
    candidate_pods: Vec<String>,
    method: String,
    route: String,
    expected: u64,
    start: u64,
    end: u64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Export {
    resource_metrics: Vec<Group>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Group {
    resource: Resource,
    scope_metrics: Vec<Scope>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resource {
    attributes: Vec<Attribute>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attribute {
    key: String,
    value: Scalar,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Scalar {
    StringValue(String),
    IntValue(String),
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    metrics: Vec<Metric>,
    #[serde(rename = "scope")]
    _scope: Option<serde::de::IgnoredAny>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Metric {
    name: String,
    unit: String,
    histogram: Histogram,
    #[serde(rename = "description")]
    _description: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Histogram {
    aggregation_temporality: u8,
    data_points: Vec<Point>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Point {
    attributes: Vec<Attribute>,
    start_time_unix_nano: String,
    time_unix_nano: String,
    explicit_bounds: Vec<serde_json::Number>,
    bucket_counts: Vec<String>,
    #[serde(default = "zero")]
    count: String,
    #[serde(default)]
    flags: u32,
    #[serde(rename = "sum")]
    _sum: Option<f64>,
    #[serde(rename = "min")]
    _min: Option<f64>,
    #[serde(rename = "max")]
    _max: Option<f64>,
}

fn zero() -> String {
    "0".into()
}

fn label<'a>(attrs: &'a [Attribute], key: &str) -> Result<&'a str> {
    let mut found = attrs.iter().filter(|a| a.key == key);
    match (found.next().map(|a| &a.value), found.next()) {
        (Some(Scalar::StringValue(v)), None) if !v.is_empty() => Ok(v),
        (Some(Scalar::IntValue(v)), None) if key == "http.response.status_code" => Ok(v),
        _ => Err("missing_or_ambiguous_identity"),
    }
}
fn number(s: &str) -> Result<u64> {
    s.parse().map_err(|_| "invalid_integer")
}
fn seconds(ns: &str) -> Result<u64> {
    let n = number(ns)?;
    if !n.is_multiple_of(1_000_000_000) {
        return Err("unaligned_time");
    }
    Ok(n / 1_000_000_000)
}
impl Plan {
    fn inventory(&self) -> Result<BTreeMap<&str, &str>> {
        self.namespace
            .parse::<Namespace>()
            .map_err(|_| "namespace")?;
        self.deployment
            .parse::<DeploymentName>()
            .map_err(|_| "deployment")?;
        self.route.parse::<Route>().map_err(|_| "route")?;
        if self.baseline == self.candidate
            || self.expected == 0
            || !self.route.starts_with('/')
            || self.method.is_empty()
            || !self.method.bytes().all(|b| b.is_ascii_uppercase())
            || self.start >= self.end
            || self.end - self.start > 86400
            || !self.start.is_multiple_of(60)
            || !self.end.is_multiple_of(60)
        {
            return Err("invalid_plan");
        }
        let mut pods = BTreeMap::new();
        for (rev, ids) in [
            (&self.baseline, &self.baseline_pods),
            (&self.candidate, &self.candidate_pods),
        ] {
            rev.parse::<Revision>().map_err(|_| "revision")?;
            if ids.is_empty() || ids.len() > 256 {
                return Err("invalid_inventory");
            }
            for id in ids {
                if id.is_empty()
                    || id.len() > 128
                    || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    || pods.insert(id.as_str(), rev.as_str()).is_some()
                {
                    return Err("invalid_inventory");
                }
            }
        }
        Ok(pods)
    }
    fn metric(&self, metric: &Metric) -> Result<()> {
        let key = (
            self.source.as_str(),
            metric.name.as_str(),
            metric.unit.as_str(),
        );
        if !matches!(
            key,
            ("otel", "http.server.request.duration", "s")
                | ("legacy", "http.server.duration", "ms")
                | ("istio", "istio_request_duration_milliseconds", "ms")
        ) || metric.histogram.aggregation_temporality != 2
            || metric.histogram.data_points.is_empty()
        {
            return Err("unsupported_histogram");
        }
        Ok(())
    }
    fn status(&self, attrs: &[Attribute]) -> Result<u64> {
        let istio = self.source == "istio";
        if attrs.len() != if istio { 4 } else { 3 }
            || label(attrs, "http.request.method")? != self.method
            || label(attrs, "http.route")? != self.route
            || istio && label(attrs, "reporter")? != "destination"
        {
            return Err("wrong_stream");
        }
        let code = number(label(attrs, "http.response.status_code")?)?;
        if !(100..=599).contains(&code) {
            return Err("invalid_status");
        }
        Ok(code)
    }
}

fn bounds(raw: &[serde_json::Number], unit: &str) -> Result<Vec<u64>> {
    if raw.is_empty() || raw.len() > 64 {
        return Err("unsupported_bounds");
    }
    let mut out = Vec::new();
    for n in raw {
        let text = n.to_string();
        let (whole, frac) = text.split_once('.').unwrap_or((&text, ""));
        let digits = frac.trim_end_matches('0');
        let places = if unit == "ms" { 0 } else { 3 };
        if digits.len() > places {
            return Err("submillisecond_bound");
        }
        let ms = number(&format!("{whole}{digits:0<places$}"))?;
        if ms > 86_400_000 || out.last().is_some_and(|last| *last >= ms) {
            return Err("invalid_bounds");
        }
        out.push(ms);
    }
    Ok(out)
}

#[derive(Default)]
struct Stream {
    identity: Option<(u64, u64)>,
    points: BTreeMap<u64, Vec<u64>>,
}
impl Stream {
    fn insert(&mut self, p: Point, code: u64, plan: &Plan) -> Result<()> {
        let at = seconds(&p.time_unix_nano)?;
        let origin = number(&p.start_time_unix_nano)?;
        if p.flags != 0
            || origin == 0
            || origin >= number(&p.time_unix_nano)?
            || at < plan.start
            || at > plan.end
            || !at.is_multiple_of(60)
            || self.identity.get_or_insert((origin, code)) != &(origin, code)
        {
            return Err("reset_or_gap");
        }
        if p.bucket_counts.len() != p.explicit_bounds.len() + 1 {
            return Err("bucket_shape");
        }
        let counts = p
            .bucket_counts
            .iter()
            .map(|s| number(s))
            .collect::<Result<Vec<_>>>()?;
        if counts.iter().try_fold(0_u64, |n, c| n.checked_add(*c)) != Some(number(&p.count)?) {
            return Err("invalid_population");
        }
        if self.points.get(&at).is_some_and(|prior| *prior != counts) {
            return Err("conflicting_retry");
        }
        self.points.insert(at, counts);
        Ok(())
    }
    fn emit(
        self,
        labels: &Value,
        bounds: &[u64],
        plan: &Plan,
        rows: &mut Vec<Value>,
    ) -> Result<u64> {
        if self.points.len() as u64 != (plan.end - plan.start) / 60 + 1 {
            return Err("missing_point");
        }
        let mut values = vec![Vec::new(); bounds.len() + 1];
        let mut previous = vec![0; bounds.len() + 1];
        let mut total = 0;
        let mut initial = 0;
        for (at, counts) in self.points {
            total = 0;
            for ((slot, prior), n) in values.iter_mut().zip(&mut previous).zip(counts) {
                if n < *prior {
                    return Err("counter_reset");
                }
                *prior = n;
                total += n;
                if total > 9_007_199_254_740_991 {
                    return Err("unsafe_integer");
                }
                slot.push(json!([at, total.to_string()]));
            }
            if at == plan.start {
                initial = total
            }
        }
        let all = values.last().ok_or("missing_count")?;
        let mut metric = labels.as_object().ok_or("missing_identity")?.clone();
        for name in ["http_requests_total", "http_request_duration_seconds_count"] {
            metric.insert("__name__".into(), json!(name));
            rows.push(json!({"metric":metric,"values":all}));
        }
        metric.insert(
            "__name__".into(),
            json!("http_request_duration_seconds_bucket"),
        );
        for (i, points) in values.into_iter().enumerate() {
            let le = bounds
                .get(i)
                .map(|n| format!("{}.{:03}", n / 1000, n % 1000))
                .unwrap_or_else(|| "+Inf".into());
            metric.insert("le".into(), json!(le));
            rows.push(json!({"metric":metric,"values":points}));
        }
        Ok(total - initial)
    }
}

pub fn normalize(input: &str) -> Result<Vec<Value>> {
    if input.len() > CAP {
        return Err("export_too_large");
    }
    let Input { plan, export } = serde_json::from_str(input).map_err(|_| "invalid_export")?;
    let pods = plan.inventory()?;
    let mut streams = BTreeMap::new();
    let mut layout = None;
    for group in export.resource_metrics {
        let attrs = group.resource.attributes;
        let pod = label(&attrs, "k8s.pod.uid")?;
        if label(&attrs, "k8s.namespace.name")? != plan.namespace
            || label(&attrs, "k8s.deployment.name")? != plan.deployment
            || pods.get(pod).copied() != Some(label(&attrs, "revgate.revision")?)
        {
            return Err("unexpected_identity");
        }
        if group.scope_metrics.len() != 1 {
            return Err("ambiguous_scope");
        }
        for scope in group.scope_metrics {
            if scope.metrics.len() != 1 {
                return Err("ambiguous_metric");
            }
            for metric in scope.metrics {
                plan.metric(&metric)?;
                for point in metric.histogram.data_points {
                    let code = plan.status(&point.attributes)?;
                    let edges = bounds(&point.explicit_bounds, &metric.unit)?;
                    if layout.get_or_insert_with(|| edges.clone()) != &edges {
                        return Err("mixed_bounds");
                    }
                    let status = if code >= 500 { "5xx" } else { "other" };
                    streams
                        .entry((pod.to_owned(), status))
                        .or_insert_with(Stream::default)
                        .insert(point, code, &plan)?;
                }
            }
        }
    }
    let edges = layout.ok_or("no_data")?;
    if pods.len() * 2 * (edges.len() + 3) > 4096 {
        return Err("too_many_series");
    }
    let mut totals = BTreeMap::new();
    let mut rows = vec![];
    for (pod, rev) in pods {
        for status in ["5xx", "other"] {
            let stream = streams
                .remove(&(pod.to_string(), status))
                .ok_or("missing_stream")?;
            let labels = json!({"namespace":plan.namespace,"deployment":plan.deployment,"revision":rev,"pod_uid":pod,"method":plan.method,"route":plan.route,"status":status});
            let delta = stream.emit(&labels, &edges, &plan, &mut rows)?;
            let count = totals.entry(rev).or_insert(0u64);
            *count = count.checked_add(delta).ok_or("overflow")?;
        }
    }
    if totals.values().any(|&n| n != plan.expected) {
        return Err("partial_run");
    }
    Ok(rows)
}
fn main() -> ExitCode {
    let mut text = String::new();
    let result = io::stdin()
        .lock()
        .take(CAP as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|_| "invalid_input")
        .and_then(|_| normalize(&text));
    let (value, code) = match result {
        Ok(rows) => (json!({"status":"validated","series":rows}), 0),
        Err(reason) => (json!({"status":"inconclusive","reason":reason}), 3),
    };
    if writeln!(io::stdout().lock(), "{value}").is_err() {
        return ExitCode::from(5);
    }
    ExitCode::from(code)
}
