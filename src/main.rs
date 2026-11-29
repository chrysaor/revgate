use std::env;
use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;
#[cfg(feature = "kubernetes")]
use std::time::Instant;

use revgate::cli::{
    Cli, Command, CompareArgs, DoctorArgs, Rendering, RevisionsArgs, SchemaName, SendArgs,
    TraceArgs,
};
use revgate::cli::{StoreArgs, StoreKind};
use revgate::clickhouse;
#[cfg(feature = "kubernetes")]
use revgate::cluster;
use revgate::diagnosis::{Check, Diagnosis};
#[cfg(feature = "kubernetes")]
use revgate::domain::ClusterView;
use revgate::domain::RevisionSummary;
use revgate::imbh;
use revgate::report::text::Rerun;
use revgate::report::{
    self, COMPARE_SCHEMA, DOCTOR_SCHEMA, EXIT_INTERNAL, REVISIONS_SCHEMA, Report, SEND_SCHEMA,
    TRACE_SCHEMA,
};
use revgate::send::SendTally;
use revgate::store::{self, TraceStore};
use revgate::target;
use revgate::trace::TraceView;
use revgate::verdict::{evidence, judge};

fn open(args: &StoreArgs) -> Box<dyn TraceStore> {
    match args.store {
        StoreKind::Imbh => Box::new(imbh::Client::new(
            &args.imbh_url,
            args.imbh_ca_file.as_ref(),
            args.attributes(),
        )),
        StoreKind::Clickhouse => Box::new(clickhouse::Client::new(
            &args.clickhouse_url,
            args.clickhouse_ca_file.as_ref(),
            args.clickhouse_table(),
            args.attributes(),
            args.clickhouse_login.clone(),
        )),
    }
}

fn compare(args: &CompareArgs) -> Report {
    let client = open(&args.store);
    let query = args.span_query();
    match store::poll(
        client.as_ref(),
        &query,
        args.expected_per_revision,
        args.timeout,
        args.poll_interval,
    ) {
        Ok(observation) => {
            let verdict = judge(
                &observation.baseline,
                &observation.candidate,
                args.expected_per_revision,
                args.max_delta_pp,
            );
            report::verdict(
                &verdict,
                &observation.baseline,
                &observation.candidate,
                &evidence(observation.candidate_failures),
                args.expected_per_revision,
                args.max_delta_pp,
            )
        }
        Err(error) => {
            eprintln!("revgate: {error}");
            report::query_failed(&error.to_string())
        }
    }
}

fn revisions(args: &RevisionsArgs) -> Report {
    #[cfg(feature = "kubernetes")]
    let deadline = Instant::now() + args.timeout - store::closing_reserve(args.timeout);
    let client = open(&args.store);
    match store::query_once(client.as_ref(), &args.revision_query(), args.timeout) {
        Ok(spans) => {
            let summaries = RevisionSummary::from_spans(&spans);
            eprintln!(
                "revgate: {} spans of {} revisions",
                spans.len(),
                summaries.len()
            );
            #[cfg(feature = "kubernetes")]
            if args.cluster {
                return cluster_revisions(args, summaries, deadline);
            }
            report::revisions(&summaries)
        }
        Err(error) => {
            eprintln!("revgate: {error}");
            report::query_failed(&error.to_string())
        }
    }
}

#[cfg(feature = "kubernetes")]
fn cluster_revisions(
    args: &RevisionsArgs,
    summaries: Vec<RevisionSummary>,
    deadline: Instant,
) -> Report {
    match cluster::read_revisions(
        args.kube_context.as_deref(),
        &args.namespace,
        &args.deployment,
        deadline.saturating_duration_since(Instant::now()),
    ) {
        Ok(replica_sets) => {
            eprintln!(
                "revgate: {} ReplicaSets of Deployment {} in the cluster",
                replica_sets.len(),
                args.deployment
            );
            report::cluster_revisions(&ClusterView::join(summaries, &replica_sets))
        }
        Err(error) => {
            eprintln!("revgate: {error}");
            report::cluster_failed(&error)
        }
    }
}

fn doctor(args: &DoctorArgs) -> Report {
    let client = open(&args.store);
    match store::observe_once(client.as_ref(), &args.doctor_query(), args.timeout) {
        Ok(observed) => {
            let diagnosis = Diagnosis::of(&observed, &Check::all(args.run_id.is_some()));
            let report = report::doctor(&diagnosis, &args.store.attributes());
            let failed = report::failed_checks(&diagnosis);
            if failed.is_empty() {
                eprintln!("revgate: {} spans, every check passed", diagnosis.spans);
            } else {
                eprintln!(
                    "revgate: {} spans, failed checks: {}",
                    diagnosis.spans,
                    failed.join(", ")
                );
            }
            report
        }
        Err(error) => {
            eprintln!("revgate: {error}");
            report::query_failed(&error.to_string())
        }
    }
}

fn trace(args: &TraceArgs) -> Report {
    let client = open(&args.store);
    let trace_id = args.trace_id.as_str();
    match store::query_trace(client.as_ref(), &args.trace_query(), args.timeout) {
        Ok(spans) => {
            let view = TraceView::from_spans(args.trace_id.clone(), spans);
            if view.span_count == 0 {
                eprintln!("revgate: trace {trace_id}: no spans in {}", client.name());
            } else {
                eprintln!("revgate: trace {trace_id}: {} spans", view.span_count);
            }
            report::trace(&view)
        }
        Err(error) => {
            eprintln!("revgate: {error}");
            report::query_failed(&error.to_string())
        }
    }
}

fn send(args: &SendArgs) -> Report {
    let outcomes = target::send(&args.plan(), args.timeout);
    let tally = SendTally::of(args.count, &outcomes);
    eprintln!(
        "revgate: sent {} of {} requests, {} answered",
        tally.sent, tally.requested, tally.answered
    );
    report::send(&args.run_id, &tally)
}

fn write_stdout(text: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{text}")?;
    stdout.flush()
}

/// Color is allowed unless `NO_COLOR` is set to a value or `TERM` is `dumb`.
fn color_allowed() -> bool {
    let no_color = env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
    let dumb = env::var_os("TERM").is_some_and(|term| term == "dumb");
    !no_color && !dumb
}

fn main() -> ExitCode {
    let cli = Cli::parse_args();
    let rendering = cli
        .command
        .output()
        .map(|output| output.rendering(io::stdout().is_terminal(), color_allowed()));
    let report = match cli.command {
        Command::Schema { command } => {
            let schema = match command {
                SchemaName::Compare => COMPARE_SCHEMA,
                SchemaName::Revisions => REVISIONS_SCHEMA,
                SchemaName::Doctor => DOCTOR_SCHEMA,
                SchemaName::Trace => TRACE_SCHEMA,
                SchemaName::Send => SEND_SCHEMA,
            };
            (Ok(schema.trim_end().to_owned()), 0)
        }
        Command::Compare(args) => encode(compare(&args), rendering, &cli.rerun),
        Command::Revisions(args) => encode(revisions(&args), rendering, &cli.rerun),
        Command::Doctor(args) => encode(doctor(&args), rendering, &cli.rerun),
        Command::Trace(args) => encode(trace(&args), rendering, &cli.rerun),
        Command::Send(args) => encode(send(&args), rendering, &cli.rerun),
    };
    let (text, code) = match report {
        (Ok(text), code) => (text, code),
        (Err(error), _) => {
            eprintln!("revgate: cannot encode the report: {error}");
            return ExitCode::from(EXIT_INTERNAL);
        }
    };
    if let Err(error) = write_stdout(&text) {
        eprintln!("revgate: cannot write to stdout: {error}");
        return ExitCode::from(EXIT_INTERNAL);
    }
    ExitCode::from(code)
}

fn encode(
    report: Report,
    rendering: Option<Rendering>,
    rerun: &Rerun,
) -> (serde_json::Result<String>, u8) {
    let text = match rendering {
        Some(Rendering::Text { color }) => Ok(report::text::render(&report, rerun, color)),
        Some(Rendering::Json) | None => serde_json::to_string(&report.output),
    };
    (text, report.status.exit_code())
}
