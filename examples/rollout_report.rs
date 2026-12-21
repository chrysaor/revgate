use revgate::aligned::{self, Source};
use revgate::cli::{self, Cli, Command, CompareArgs, Sample};
use revgate::clickhouse;
use revgate::store::LiveQuery;
use revgate::verdict::{Kind, Policy, judge_deadline, judge_routes};
use serde::Deserialize;
use std::io::Write;
use std::num::NonZeroU64;
use std::process::ExitCode;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Required,
    Report,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Objective {
    ms: NonZeroU64,
    mode: Mode,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    #[serde(default, deserialize_with = "selected")]
    p95: Option<Objective>,
    #[serde(default, deserialize_with = "selected")]
    p99: Option<Objective>,
}

fn selected<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Objective>, D::Error> {
    Objective::deserialize(d).map(Some)
}

fn label(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .map(|c| {
            if c.is_ascii_punctuation() && !matches!(c, '/' | '-' | '.') {
                format!("&#{};", c as u32)
            } else {
                c.to_string()
            }
        })
        .collect()
}

pub fn evaluate(args: &CompareArgs, plan: &str) -> Result<(u8, String), &'static str> {
    let plan: Plan = serde_json::from_str(plan).map_err(|_| "invalid rollout policy")?;
    let selected = [("95", plan.p95), ("99", plan.p99)];
    let mut checks = vec![];
    let mut limits = vec![];
    for (pct, objective) in selected {
        if let Some(o) = objective {
            if o.ms.get() == u64::MAX {
                return Err("invalid deadline");
            }
            limits.push((o.ms, pct.parse().map_err(|_| "invalid percentile")?));
            checks.push((pct, o.mode));
        }
    }
    if checks.is_empty() || args.deadline_ms.is_some() || args.strict || args.kubernetes.cluster {
        return Err(
            "select p95 or p99 and use explicit live revisions without --strict or --deadline-ms",
        );
    }
    let (baseline, candidate) = args.given().ok_or("missing revisions")?;
    let Sample::Live(window) = args.sample(cli::now()).map_err(|_| "invalid window")? else {
        return Err("expected live window");
    };
    let q = LiveQuery {
        namespace: args.namespace.clone(),
        deployment: args.deployment.clone(),
        routes: args.routes.clone(),
        baseline,
        candidate,
        window,
    };
    let client;
    let (source, name) = if let Some(table) = &args.clickhouse_metrics_table {
        client = clickhouse::Client::new(
            &args.store.clickhouse_url,
            args.store.clickhouse_ca_file.as_ref(),
            clickhouse::Table {
                database: args.store.clickhouse_database.clone(),
                table: table.clone(),
            },
            args.store.attributes(),
            args.store.clickhouse_login.clone(),
        );
        (Source::Clickhouse(&client), "ClickHouse")
    } else {
        (
            Source::Prometheus(args.prometheus_url.as_ref().ok_or("missing source")?),
            "Prometheus",
        )
    };
    let floor = args.expected_per_revision;
    let margin = args.max_delta_pp;
    let policy = Policy {
        ceiling: args.ceiling,
        both: args.ceiling_scope.as_deref() == Some("both"),
        strict: false,
        incomplete_probes: false,
    };
    let mut body = format!(
        "{} / {} · {} → {}\n\n{name} · {} to {} · minimum {floor} requests per revision and route · 5xx delta ≤ {} pp\n\n",
        label(q.namespace.as_str()),
        label(q.deployment.as_str()),
        label(q.baseline.as_str()),
        label(q.candidate.as_str()),
        window.start(),
        window.end(),
        margin.nearest_f64()
    );
    if let Some(limit) = args.ceiling {
        body.push_str(&format!(
            "5xx ceiling {}% ({})\n\n",
            limit.value(),
            if policy.both { "both" } else { "candidate" }
        ));
    }
    let Ok(results) = aligned::read_many(
        source,
        args.baseline_pods.as_ref().ok_or("missing baseline pods")?,
        args.candidate_pods
            .as_ref()
            .ok_or("missing candidate pods")?,
        &q,
        args.timeout,
        &limits,
    ) else {
        return Ok((
            4,
            format!("# Rollout · Query failed\n\n{body}Hold promotion. No validated snapshot.\n"),
        ));
    };
    body.push_str("| Route | Check | Mode | Baseline | Candidate | Outcome | Evidence |\n|---|---|---|---:|---:|---|---|\n");
    if results.len() != checks.len() || results.is_empty() {
        return Err("incomplete objective set");
    }
    let mut overall = Kind::Pass;
    for (index, ((pct, mode), data)) in checks.into_iter().zip(results).enumerate() {
        if data.observations.is_empty()
            || data.observations.len() != q.routes.as_slice().len()
            || data.coverage.len() != data.observations.len()
        {
            return Err("incomplete route set");
        }
        for (r, c) in judge_routes(data.observations, floor, margin, None)
            .into_iter()
            .zip(data.coverage)
        {
            let route = label(r.route.as_str());
            let b = &r.baseline;
            let a = &r.candidate;
            if index == 0 {
                let assessment = policy.assess(&r, floor, margin);
                let mut rate = assessment.as_ref().map_or(r.kind(), |v| v.kind);
                if c.reason != "complete" {
                    rate = rate.max(Kind::Inconclusive);
                }
                overall = overall.max(rate);
                let reason = assessment.map_or_else(
                    || c.reason.to_owned(),
                    |v| format!("{} / {} / {}", c.reason, v.baseline, v.candidate),
                );
                body.push_str(&format!(
                    "| {route} | 5xx | required | {}/{} | {}/{} | {rate:?} | {reason} |\n",
                    b.http_5xx, b.observed, a.http_5xx, a.observed
                ));
            }
            let sample = c.deadline.ok_or("missing objective")?;
            let v = judge_deadline(&sample, b.observed, a.observed, floor.get());
            let role = match mode {
                Mode::Required => {
                    overall = overall.max(v.kind);
                    "required"
                }
                Mode::Report => "report",
            };
            let fraction = |n: Result<u64, &str>, total: u64| {
                n.map_or_else(|_| "unknown".to_owned(), |x| format!("{x}/{total}"))
            };
            body.push_str(&format!(
                "| {route} | p{pct} ≤ {} ms | {role} | {} | {} | {:?} | {} / {} |\n",
                sample.milliseconds,
                fraction(sample.baseline, b.observed),
                fraction(sample.candidate, a.observed),
                v.kind,
                v.baseline_reason,
                v.candidate_reason
            ));
        }
    }
    let code = match overall {
        Kind::Pass => 0,
        Kind::Regression => 1,
        Kind::Inconclusive => 3,
    };
    Ok((code, format!("# Rollout · {overall:?}\n\n{body}")))
}

fn main() -> ExitCode {
    let Command::Compare(args) = Cli::parse_args().command else {
        return ExitCode::from(2);
    };
    let result = std::env::var("REVGATE_OBJECTIVES")
        .map_err(|_| "set REVGATE_OBJECTIVES")
        .and_then(|plan| evaluate(&args, &plan));
    match result {
        Ok((code, body)) => {
            if std::io::stdout().lock().write_all(body.as_bytes()).is_ok() {
                ExitCode::from(code)
            } else {
                ExitCode::from(5)
            }
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}
