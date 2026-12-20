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
    let selector = format!(
        "{{{metric},namespace=\"{}\",deployment=\"{}\"}}[{}s]",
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
