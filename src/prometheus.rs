//! Read-only, aligned Prometheus counter snapshots.

use crate::aligned::Series;
use serde::Deserialize;

use crate::aligned::Endpoint;
use std::time::Duration;

use crate::store::{LiveQuery, QueryError};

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

fn invalid() -> QueryError {
    QueryError::new("invalid Prometheus response".into())
}
fn transport() -> QueryError {
    QueryError::new("Prometheus request failed".into())
}

fn alternatives<'a>(values: impl IntoIterator<Item = &'a str>) -> String {
    let distinct = values
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();
    distinct
        .into_iter()
        .map(|s| {
            let mut escaped = String::new();
            for c in s.chars() {
                if c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-') {
                    escaped.push(c);
                } else {
                    escaped.push_str(&format!(r"\\x{{{:x}}}", c as u32));
                }
            }
            escaped
        })
        .collect::<Vec<_>>()
        .join("|")
}

pub(crate) fn fetch(
    endpoint: &Endpoint,
    query: &LiveQuery,
    timeout: Duration,
    histogram: bool,
) -> Result<Vec<Series>, QueryError> {
    let end = query.window.end().unix_nanos() / 1_000_000_000;
    let start = query.window.start().unix_nanos() / 1_000_000_000;
    let metric = if histogram {
        r#"__name__=~"http_requests_total|http_request_duration_seconds_(count|bucket)""#
    } else {
        r#"__name__="http_requests_total""#
    };
    let mut groups = std::collections::BTreeMap::<_, std::collections::BTreeSet<_>>::new();
    for route in query.routes.as_slice() {
        let (method, path) = route.as_str().split_once(' ').ok_or_else(invalid)?;
        groups.entry(method).or_default().insert(path);
    }
    let revisions = alternatives([query.baseline.as_str(), query.candidate.as_str()]);
    let select = |methods: String, paths: String| {
        format!(
            r#"{{{metric},namespace="{}",deployment="{}",revision=~"{revisions}",method=~"{methods}",route=~"{paths}"}}"#,
            query.namespace.as_str(),
            query.deployment.as_str()
        )
    };
    let span = end - start + 1;
    let first = groups.values().next().ok_or_else(invalid)?;
    let selector = if groups.values().all(|paths| paths == first) {
        let raw = select(
            alternatives(groups.keys().copied()),
            alternatives(first.iter().copied()),
        );
        format!("{raw}[{span}s]")
    } else {
        let mut grid = Vec::new();
        let mut between = Vec::new();
        for (method, paths) in groups {
            let raw = select(alternatives([method]), alternatives(paths));
            grid.push(format!("last_over_time({raw}[1ms])"));
            between.push(format!("last_over_time({raw}[59999ms] offset -29999ms)"));
        }
        let grid = grid.join(" or ");
        let between = between.join(" or ");
        format!(
            "((({grid}) and on() (vector(time() % 60) == 0)) or (({between}) and on() (vector(time() % 60) != 0)))[{span}s:30s]"
        )
    };
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(timeout))
        .build()
        .into();
    let url = format!("{}/api/v1/query", endpoint.0);
    let token = std::env::var_os("REVGATE_PROMETHEUS_TOKEN")
        .map(|token| {
            token
                .to_str()
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
                .map(|s| format!("Bearer {s}"))
                .ok_or_else(transport)
        })
        .transpose()?;
    let mut response = if selector.len() > 1024 {
        let mut req = agent.post(url);
        if let Some(value) = token {
            req = req.header("Authorization", value);
        }
        req.send_form([("query", selector), ("time", end.to_string())])
    } else {
        let mut req = agent
            .get(url)
            .query("query", selector)
            .query("time", end.to_string());
        if let Some(value) = token {
            req = req.header("Authorization", value);
        }
        req.call()
    }
    .map_err(|_| transport())?;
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
