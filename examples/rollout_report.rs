use revgate::aligned::{self, Source};
use revgate::cli::{self, Cli, Command, CompareArgs, Sample};
use revgate::clickhouse;
use revgate::store::LiveQuery;
use revgate::verdict::{Kind, Policy, judge_deadline, judge_routes};
#[path = "rollout_report/view.rs"]
mod view;
use serde::Deserialize;
use std::io::Write;
use std::num::NonZeroU64;
use std::process::ExitCode;
use view::{Report, Row};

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
    let report = collect(args, plan)?;
    Ok((report.code, report.markdown()))
}

pub fn collect(args: &CompareArgs, plan: &str) -> Result<Report, &'static str> {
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
    let mut report = Report {
        code: 4,
        status: "Query failed",
        service: format!("{} / {}", q.namespace.as_str(), q.deployment.as_str()),
        baseline: q.baseline.to_string(),
        candidate: q.candidate.to_string(),
        source: name,
        window: format!("{} to {}", window.start(), window.end()),
        floor: floor.get(),
        margin: margin.nearest_f64(),
        ceiling: args.ceiling.map(|value| {
            format!(
                "{}% ({})",
                value.value(),
                if policy.both { "both" } else { "candidate" }
            )
        }),
        objectives: checks
            .iter()
            .zip(&limits)
            .map(|((pct, mode), (ms, _))| {
                format!(
                    "p{pct} ≤ {ms} ms · {}",
                    match mode {
                        Mode::Required => "required",
                        Mode::Report => "report",
                    }
                )
            })
            .collect(),
        rows: vec![],
    };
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
        return Ok(report);
    };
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
            let raw = r.route.as_str();
            let route = if raw.contains("://") || raw.contains('@') {
                "[redacted route]"
            } else {
                raw.split(['?', '#']).next().unwrap_or("")
            };
            let coverage = format!(
                "{} · {} / {} Pods",
                c.reason, c.baseline_pods, c.candidate_pods
            );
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
                report.rows.push(Row {
                    route: route.into(),
                    check: "5xx".into(),
                    mode: "required",
                    baseline: format!("{}/{}", b.http_5xx, b.observed),
                    candidate: format!("{}/{}", a.http_5xx, a.observed),
                    outcome: format!("{rate:?}"),
                    reason,
                    coverage: coverage.clone(),
                });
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
            report.rows.push(Row {
                route: route.into(),
                check: format!("p{pct} ≤ {} ms", sample.milliseconds),
                mode: role,
                baseline: fraction(sample.baseline, b.observed),
                candidate: fraction(sample.candidate, a.observed),
                outcome: format!("{:?}", v.kind),
                reason: format!("{} / {}", v.baseline_reason, v.candidate_reason),
                coverage,
            });
        }
    }
    let code = match overall {
        Kind::Pass => 0,
        Kind::Regression => 1,
        Kind::Inconclusive => 3,
    };
    report.code = code;
    report.status = match overall {
        Kind::Pass => "Pass",
        Kind::Regression => "Regression",
        Kind::Inconclusive => "Inconclusive",
    };
    Ok(report)
}

struct Destination {
    dir: std::path::PathBuf,
    _lock: std::fs::File,
}
impl Destination {
    fn start(dir: std::path::PathBuf) -> std::io::Result<Self> {
        let lock = std::fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(".revgate.lock"))?;
        lock.try_lock()?;
        let dest = Self { dir, _lock: lock };
        dest.publish("<!doctype html><html lang=en><meta charset=utf-8><title>RevGate · Hold</title><h1>Hold promotion</h1><p>No completed report for this invocation.</p></html>")?;
        Ok(dest)
    }
    fn publish(&self, html: &str) -> std::io::Result<()> {
        let staging = self
            .dir
            .join(format!(".rollout-{}.tmp", std::process::id()));
        let mut file = std::fs::File::create_new(&staging)?;
        let result = (|| {
            file.write_all(html.as_bytes())?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&staging, self.dir.join("rollout.html"))
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(staging);
        }
        result
    }
}
fn run() -> std::io::Result<u8> {
    let dest = std::env::var_os("REVGATE_REPORT_DIR")
        .map(|path| Destination::start(path.into()))
        .transpose()?;
    let Command::Compare(args) = Cli::parse_args().command else {
        return Ok(2);
    };
    let json = match std::env::var("REVGATE_REPORT_FORMAT") {
        Ok(format) if format == "json" => true,
        Ok(format) if format == "markdown" => false,
        Err(std::env::VarError::NotPresent) => false,
        _ => {
            eprintln!("REVGATE_REPORT_FORMAT must be json or markdown");
            return Ok(2);
        }
    };
    let result = std::env::var("REVGATE_OBJECTIVES")
        .map_err(|_| "set REVGATE_OBJECTIVES")
        .and_then(|plan| collect(&args, &plan));
    let report = match result {
        Ok(report) => report,
        Err(message) => {
            eprintln!("{message}");
            return Ok(2);
        }
    };
    let body = if json {
        serde_json::to_string(&report)? + "\n"
    } else {
        report.markdown()
    };
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(body.as_bytes())?;
    stdout.flush()?;
    if let Some(d) = dest {
        d.publish(&report.html())?;
    }
    Ok(report.code)
}
fn main() -> ExitCode {
    ExitCode::from(run().unwrap_or_else(|_| {
        eprintln!("Report output failed. Hold promotion.");
        5
    }))
}

#[test]
fn replace_prior_pass_before_parsing() -> std::io::Result<()> {
    let dir = std::env::temp_dir().join(format!("revgate-report-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let path = dir.join("rollout.html");
    std::fs::write(&path, "Pass")?;
    let dest = Destination::start(dir.clone())?;
    assert!(std::fs::read_to_string(&path)?.contains("Hold promotion"));
    assert!(Destination::start(dir.clone()).is_err());
    dest.publish("Regression")?;
    assert_eq!(std::fs::read_to_string(&path)?, "Regression");
    drop(dest);
    std::fs::remove_file(path)?;
    std::fs::remove_file(dir.join(".revgate.lock"))?;
    std::fs::remove_dir(dir)
}
