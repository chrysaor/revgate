//! Read-only, aligned Prometheus counter snapshots.

use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use std::time::{Duration, Instant};

use crate::domain::{Coverage, RevisionTally, RouteObservation};
use crate::store::{LiveQuery, QueryError};

#[derive(Clone, Debug)]
pub struct Endpoint(String);

impl FromStr for Endpoint {
    type Err = &'static str;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let error = "Prometheus needs an HTTPS origin or a loopback HTTP origin";
        let uri = s.parse::<ureq::http::Uri>().map_err(|_| error)?;
        if s.contains(['@', '?', '#', '\\']) || uri.path() != "/" || uri.host().is_none() {
            return Err(error);
        }
        match uri.scheme_str() {
            #[cfg(feature = "tls")]
            Some("https") => {}
            Some("http") if matches!(uri.host(), Some("127.0.0.1" | "[::1]")) => {}
            _ => return Err(error),
        }
        Ok(Self(s.trim_end_matches('/').to_owned()))
    }
}

#[derive(Clone, Debug)]
pub struct Pods(BTreeSet<String>);

impl FromStr for Pods {
    type Err = &'static str;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut pods = BTreeSet::new();
        for uid in s.split(',') {
            if uid.is_empty()
                || uid.len() > 128
                || !uid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || !pods.insert(uid.to_owned())
                || pods.len() > 256
            {
                return Err("expected 1 to 256 distinct comma-separated pod UIDs");
            }
        }
        Ok(Self(pods))
    }
}

impl Pods {
    pub fn overlaps(&self, other: &Self) -> bool {
        !self.0.is_disjoint(&other.0)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    status: String,
    #[serde(default)]
    warnings: Vec<String>,
    #[serde(default)]
    infos: Vec<String>,
    data: Data,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Data {
    #[serde(rename = "resultType")]
    kind: String,
    result: Vec<Series>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Series {
    metric: Labels,
    values: Vec<(f64, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Labels {
    #[serde(rename = "__name__")]
    name: String,
    namespace: String,
    deployment: String,
    revision: String,
    pod_uid: String,
    method: String,
    route: String,
    status: String,
    job: Option<String>,
    instance: Option<String>,
}

fn invalid() -> QueryError {
    QueryError::new("invalid Prometheus response".into())
}
fn transport() -> QueryError {
    QueryError::new("Prometheus request failed".into())
}

fn fetch(
    endpoint: &Endpoint,
    query: &LiveQuery,
    timeout: Duration,
) -> Result<Vec<Series>, QueryError> {
    let end = query.window.end().unix_nanos() / 1_000_000_000;
    let start = query.window.start().unix_nanos() / 1_000_000_000;
    let selector = format!(
        "http_requests_total{{namespace=\"{}\",deployment=\"{}\"}}[{}s]",
        query.namespace.as_str(),
        query.deployment.as_str(),
        end - start + 1
    );
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(timeout))
        .build()
        .into();
    let mut request = agent
        .get(format!("{}/api/v1/query", endpoint.0))
        .query("query", selector)
        .query("time", end.to_string());
    if let Some(token) = std::env::var_os("REVGATE_PROMETHEUS_TOKEN") {
        let token = token
            .to_str()
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
            .ok_or_else(transport)?;
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let mut response = request.call().map_err(|_| transport())?;
    if response.status().as_u16() != 200 {
        return Err(transport());
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(16 * 1024 * 1024)
        .read_to_vec()
        .map_err(|_| transport())?;
    let answer: Answer = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if answer.status != "success"
        || !answer.warnings.is_empty()
        || !answer.infos.is_empty()
        || answer.data.kind != "matrix"
        || answer.data.result.len() > 4096
    {
        return Err(QueryError::new(
            "partial or unsupported Prometheus response".into(),
        ));
    }
    Ok(answer.data.result)
}

fn samples(
    values: Vec<(f64, String)>,
    start: i64,
    end: i64,
) -> Result<Result<u64, &'static str>, QueryError> {
    if values.len() as i64 != (end - start) / 60 + 1 {
        return Ok(Err("scrape_gap"));
    }
    let mut previous = None;
    let mut total = 0;
    for (i, (at, raw)) in values.into_iter().enumerate() {
        if at != (start + i as i64 * 60) as f64 {
            return Ok(Err("scrape_gap"));
        }
        let value = raw
            .parse::<u64>()
            .ok()
            .filter(|v| *v < (1 << 53))
            .ok_or_else(invalid)?;
        if let Some(last) = previous {
            let Some(delta) = value.checked_sub(last) else {
                return Ok(Err("counter_reset"));
            };
            total += delta;
        }
        previous = Some(value);
    }
    Ok(Ok(total))
}

pub struct Readout {
    pub observations: Vec<RouteObservation>,
    pub coverage: Vec<Coverage>,
}

pub fn read(
    endpoint: &Endpoint,
    baseline: &Pods,
    candidate: &Pods,
    q: &LiveQuery,
    timeout: Duration,
) -> Result<Readout, QueryError> {
    let started = Instant::now();
    if timeout.is_zero() {
        return Err(transport());
    }
    let start = q.window.start().unix_nanos() / 1_000_000_000;
    let end = q.window.end().unix_nanos() / 1_000_000_000;
    let mut counts = BTreeMap::new();
    for series in fetch(endpoint, q, timeout)? {
        let m = series.metric;
        if m.namespace != q.namespace.as_str() || m.deployment != q.deployment.as_str() {
            continue;
        }
        if m.name != "http_requests_total"
            || !matches!(m.status.as_str(), "other" | "5xx")
            || m.job.as_deref() == Some("")
            || m.instance.as_deref() == Some("")
        {
            return Err(invalid());
        }
        if m.method.is_empty()
            || m.method.contains(char::is_whitespace)
            || !m.route.starts_with('/')
        {
            return Err(invalid());
        }
        let route = format!("{} {}", m.method, m.route);
        if q.routes.find(&route).is_none() {
            continue;
        }
        let pods = if m.revision == q.baseline.as_str() {
            baseline
        } else if m.revision == q.candidate.as_str() {
            candidate
        } else {
            continue;
        };
        if !pods.0.contains(&m.pod_uid) {
            return Err(QueryError::new("unexpected Prometheus replica".into()));
        }
        let key = (route, m.pod_uid, m.status);
        if counts
            .insert(key, samples(series.values, start, end)?)
            .is_some()
        {
            return Err(QueryError::new("duplicate Prometheus series".into()));
        }
    }
    let mut observations = RouteObservation::of_routes(&q.routes, &q.baseline, &q.candidate, &[]);
    let mut coverage = vec![];
    for route in &mut observations {
        let mut reason = "complete";
        let mut fill = |pods: &Pods, tally: &mut RevisionTally| -> Result<(), QueryError> {
            let mut totals = Vec::new();
            for pod in &pods.0 {
                let get = |status: &str| {
                    counts
                        .get(&(
                            route.route.as_str().to_owned(),
                            pod.clone(),
                            status.to_owned(),
                        ))
                        .copied()
                        .unwrap_or(Err("missing_series"))
                };
                match (get("other"), get("5xx")) {
                    (Ok(other), Ok(errors)) => totals.push((other, errors)),
                    (Err(gap), _) | (_, Err(gap)) => {
                        reason = gap;
                        return Ok(());
                    }
                }
            }
            tally.merge_replicas(&totals).ok_or_else(invalid)?;
            if tally.observed == 0 {
                reason = "empty_denominator";
            }
            Ok(())
        };
        fill(baseline, &mut route.observation.baseline)?;
        fill(candidate, &mut route.observation.candidate)?;
        coverage.push(Coverage {
            reason,
            baseline_pods: baseline.0.len(),
            candidate_pods: candidate.0.len(),
        });
    }
    if started.elapsed() >= timeout {
        return Err(transport());
    }
    Ok(Readout {
        observations,
        coverage,
    })
}
