//! Common completeness checks for cumulative counters and classic histograms.
use crate::domain::{
    Coverage, DeadlineSample, Histogram, HistogramPair, Percentage, RevisionTally, RouteObservation,
};
use crate::store::{LiveQuery, QueryError};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::str::FromStr;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Endpoint(pub(crate) String);

impl FromStr for Endpoint {
    type Err = &'static str;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let error = "Aligned metrics need an HTTPS origin or a loopback HTTP origin";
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

pub enum Source<'a> {
    Prometheus(&'a Endpoint),
    Clickhouse(&'a crate::clickhouse::Client),
}
fn invalid() -> QueryError {
    QueryError::new("invalid aligned metric response".into())
}
fn transport() -> QueryError {
    QueryError::new("metric query timed out".into())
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
pub(crate) struct Series {
    pub(crate) metric: Labels,
    pub(crate) values: Vec<(f64, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Labels {
    #[serde(rename = "__name__")]
    name: String,
    namespace: String,
    deployment: String,
    revision: String,
    pod_uid: String,
    method: String,
    route: String,
    status: String,
    le: Option<String>,
    job: Option<String>,
    instance: Option<String>,
}

#[derive(Debug)]
struct Counter {
    points: Vec<u64>,
    total: u64,
}

type Reading = Result<Counter, &'static str>;

fn samples(values: Vec<(f64, String)>, start: i64, end: i64) -> Result<Reading, QueryError> {
    if values.len() as i64 != (end - start) / 60 + 1 {
        return Ok(Err("scrape_gap"));
    }
    let mut points = Vec::with_capacity(values.len());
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
        points.push(value);
        previous = Some(value);
    }
    Ok(Ok(Counter { points, total }))
}

fn boundary(le: &str) -> Result<u64, QueryError> {
    if le == "+Inf" {
        return Ok(u64::MAX);
    }
    let (whole, fraction) = le.split_once('.').unwrap_or((le, ""));
    if whole.is_empty()
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
        || le.ends_with('.')
    {
        return Err(invalid());
    }
    let digits = fraction.trim_end_matches('0');
    if digits.len() > 3 {
        return Err(invalid());
    }
    let ms = format!("{whole}{digits:0<3}")
        .parse::<u64>()
        .map_err(|_| invalid())?;
    if ms == u64::MAX {
        return Err(invalid());
    }
    Ok(ms)
}

#[derive(Default)]
struct Population {
    requests: Option<Reading>,
    count: Option<Reading>,
    buckets: BTreeMap<u64, Reading>,
}

impl Population {
    fn insert(
        &mut self,
        name: &str,
        le: Option<&str>,
        value: Reading,
        histogram: bool,
    ) -> Result<(), QueryError> {
        let previous = match (name, le) {
            ("http_requests_total", None) => self.requests.replace(value),
            ("http_request_duration_seconds_count", None) if histogram => self.count.replace(value),
            ("http_request_duration_seconds_bucket", Some(le)) if histogram => {
                self.buckets.insert(boundary(le)?, value)
            }
            _ => return Err(invalid()),
        };
        if previous.is_some() {
            return Err(QueryError::new("duplicate aligned metric series".into()));
        }
        Ok(())
    }

    fn requests(&self) -> Result<&Counter, &'static str> {
        self.requests
            .as_ref()
            .ok_or("missing_series")?
            .as_ref()
            .map_err(|e| *e)
    }

    fn within(&self, deadline: u64) -> Result<Result<u64, &'static str>, QueryError> {
        Ok(self.validate()?.and_then(|()| {
            self.buckets
                .get(&deadline)
                .ok_or("missing_deadline_bucket")?
                .as_ref()
                .map(|b| b.total)
                .map_err(|e| *e)
        }))
    }

    fn validate(&self) -> Result<Result<(), &'static str>, QueryError> {
        let Ok(requests) = self.requests() else {
            return Ok(Err("missing_population"));
        };
        let Some(count) = &self.count else {
            return Ok(Err("missing_count"));
        };
        let count = match count {
            Ok(c) => c,
            Err(reason) => return Ok(Err(reason)),
        };
        if count.points != requests.points {
            return Err(invalid());
        }
        if !self.buckets.contains_key(&u64::MAX) {
            return Ok(Err("missing_infinite_bucket"));
        }
        let mut prior: Option<&Counter> = None;
        for (&ms, reading) in &self.buckets {
            let bucket = match reading {
                Ok(b) => b,
                Err(reason) => return Ok(Err(reason)),
            };
            if ms == u64::MAX && bucket.points != count.points {
                return Err(invalid());
            }
            if let Some(smaller) = prior {
                let mut last = 0;
                for (a, b) in smaller.points.iter().zip(&bucket.points) {
                    let distance = b.checked_sub(*a).ok_or_else(invalid)?;
                    if distance < last {
                        return Err(invalid());
                    }
                    last = distance;
                }
            }
            prior = Some(bucket);
        }
        Ok(Ok(()))
    }
}

type Populations = BTreeMap<(String, String, String), Population>;

fn distributions(
    counts: &Populations,
    route: &str,
    baseline: &Pods,
    candidate: &Pods,
) -> Result<HistogramPair, QueryError> {
    let mut boundaries = None;
    let mut aggregate = |pods: &Pods| -> Result<Result<Histogram, &'static str>, QueryError> {
        let mut totals = Histogram::new();
        for pod in &pods.0 {
            for status in ["other", "5xx"] {
                let Some(population) =
                    counts.get(&(route.to_owned(), pod.clone(), status.to_owned()))
                else {
                    return Ok(Err("missing_series"));
                };
                if let Err(reason) = population.validate()? {
                    return Ok(Err(reason));
                }
                let keys = population.buckets.keys().copied().collect::<Vec<_>>();
                if keys.len() < 2 || boundaries.get_or_insert_with(|| keys.clone()) != &keys {
                    return Ok(Err("incompatible_buckets"));
                }
                if status == "other" {
                    for (&ms, reading) in &population.buckets {
                        let bucket = reading.as_ref().map_err(|_| invalid())?;
                        let sum = totals.entry(ms).or_default();
                        *sum = sum.checked_add(bucket.total).ok_or_else(invalid)?;
                    }
                }
            }
        }
        Ok(Ok(totals))
    };
    let b = aggregate(baseline)?;
    let c = aggregate(candidate)?;
    Ok(b.and_then(|b| c.map(|c| (b, c))))
}

pub struct Readout {
    pub observations: Vec<RouteObservation>,
    pub coverage: Vec<Coverage>,
}

pub fn read(
    source: Source<'_>,
    baseline: &Pods,
    candidate: &Pods,
    q: &LiveQuery,
    timeout: Duration,
    deadline: Option<(NonZeroU64, Percentage)>,
) -> Result<Readout, QueryError> {
    read_many(source, baseline, candidate, q, timeout, deadline.as_slice())?
        .pop()
        .ok_or_else(invalid)
}

/// Read one snapshot for up to two deadlines. An empty slice reads only counters.
/// Results follow input order, with one counter result when no deadline is given.
pub fn read_many(
    source: Source<'_>,
    baseline: &Pods,
    candidate: &Pods,
    q: &LiveQuery,
    timeout: Duration,
    deadlines: &[(NonZeroU64, Percentage)],
) -> Result<Vec<Readout>, QueryError> {
    snapshots(source, baseline, candidate, q, timeout, deadlines, None)
}

/// Read counters and optional deadlines and distributions in the same request.
pub fn read_snapshot(
    source: Source<'_>,
    baseline: &Pods,
    candidate: &Pods,
    q: &LiveQuery,
    timeout: Duration,
    deadline: Option<(NonZeroU64, Percentage)>,
    histograms: Option<&mut Vec<HistogramPair>>,
) -> Result<Readout, QueryError> {
    snapshots(
        source,
        baseline,
        candidate,
        q,
        timeout,
        deadline.as_slice(),
        histograms,
    )?
    .pop()
    .ok_or_else(invalid)
}

fn snapshots(
    source: Source<'_>,
    baseline: &Pods,
    candidate: &Pods,
    q: &LiveQuery,
    timeout: Duration,
    deadlines: &[(NonZeroU64, Percentage)],
    histograms: Option<&mut Vec<HistogramPair>>,
) -> Result<Vec<Readout>, QueryError> {
    if deadlines.len() > 2
        || deadlines.iter().any(|(ms, _)| ms.get() == u64::MAX)
        || baseline.overlaps(candidate)
        || q.baseline == q.candidate
    {
        return Err(invalid());
    }
    let histogram = histograms.is_some() || !deadlines.is_empty();
    let started = Instant::now();
    if timeout.is_zero() {
        return Err(transport());
    }
    let start = q.window.start().unix_nanos() / 1_000_000_000;
    let end = q.window.end().unix_nanos() / 1_000_000_000;
    let mut counts: BTreeMap<_, Population> = BTreeMap::new();
    let series = match source {
        Source::Prometheus(endpoint) => crate::prometheus::fetch(endpoint, q, timeout, histogram)?,
        Source::Clickhouse(client) => client.snapshots(q, timeout, histogram)?,
    };
    if series.len() > 4096 {
        return Err(invalid());
    }
    for series in series {
        let m = series.metric;
        if m.namespace != q.namespace.as_str() || m.deployment != q.deployment.as_str() {
            continue;
        }
        if !matches!(m.status.as_str(), "other" | "5xx")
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
            return Err(QueryError::new("unexpected aligned metric replica".into()));
        }
        let key = (route, m.pod_uid, m.status);
        counts.entry(key).or_default().insert(
            &m.name,
            m.le.as_deref(),
            samples(series.values, start, end)?,
            histogram,
        )?;
    }
    let mut results = Vec::new();
    for i in 0..deadlines.len().max(1) {
        results.push(summarize(
            &counts,
            baseline,
            candidate,
            q,
            deadlines.get(i).copied(),
        )?);
    }
    if let Some(histograms) = histograms {
        *histograms = q
            .routes
            .as_slice()
            .iter()
            .map(|r| distributions(&counts, r.as_str(), baseline, candidate))
            .collect::<Result<_, _>>()?;
    }
    if started.elapsed() >= timeout {
        return Err(transport());
    }
    Ok(results)
}

fn summarize(
    counts: &Populations,
    baseline: &Pods,
    candidate: &Pods,
    q: &LiveQuery,
    deadline: Option<(NonZeroU64, Percentage)>,
) -> Result<Readout, QueryError> {
    let mut observations = RouteObservation::of_routes(&q.routes, &q.baseline, &q.candidate, &[]);
    let mut coverage = vec![];
    for route in &mut observations {
        let mut reason = "complete";
        let mut fill = |pods: &Pods,
                        tally: &mut RevisionTally|
         -> Result<Result<u64, &'static str>, QueryError> {
            let mut totals = Vec::new();
            let mut fast = Ok(0u64);
            for pod in &pods.0 {
                let mut get = |status: &str| -> Result<Result<u64, &'static str>, QueryError> {
                    let Some(population) = counts.get(&(
                        route.route.as_str().to_owned(),
                        pod.clone(),
                        status.to_owned(),
                    )) else {
                        return Ok(Err("missing_series"));
                    };
                    if let Some((limit, _)) = deadline {
                        match population.within(limit.get())? {
                            Ok(n) => {
                                if let Ok(sum) = &mut fast {
                                    *sum = sum.checked_add(n).ok_or_else(invalid)?;
                                }
                            }
                            Err(gap) => fast = Err(gap),
                        }
                    }
                    Ok(population.requests().map(|c| c.total))
                };
                match (get("other")?, get("5xx")?) {
                    (Ok(other), Ok(errors)) => totals.push((other, errors)),
                    (Err(gap), _) | (_, Err(gap)) => {
                        reason = gap;
                        return Ok(Err(gap));
                    }
                }
            }
            tally.merge_replicas(&totals).ok_or_else(invalid)?;
            if tally.observed == 0 {
                reason = "empty_denominator";
            }
            Ok(fast)
        };
        let base = fill(baseline, &mut route.observation.baseline)?;
        let cand = fill(candidate, &mut route.observation.candidate)?;
        coverage.push(Coverage {
            reason,
            deadline: deadline.map(|(milliseconds, minimum)| DeadlineSample {
                milliseconds,
                minimum,
                baseline: base,
                candidate: cand,
            }),
            baseline_pods: baseline.0.len(),
            candidate_pods: candidate.0.len(),
        });
    }
    Ok(Readout {
        observations,
        coverage,
    })
}
