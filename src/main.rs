use std::io::{self, Write};
use std::process::ExitCode;
#[cfg(feature = "kubernetes")]
use std::time::Instant;

use revgate::cli::{
    Cli, Command, CompareArgs, DoctorArgs, RevisionsArgs, SchemaName, SendArgs, TraceArgs,
};
#[cfg(feature = "kubernetes")]
use revgate::cluster;
use revgate::diagnosis::{Check, Diagnosis};
#[cfg(feature = "kubernetes")]
use revgate::domain::ClusterView;
use revgate::domain::RevisionSummary;
use revgate::imbh::{self, Client};
use revgate::report::{
    self, COMPARE_SCHEMA, DOCTOR_SCHEMA, EXIT_INTERNAL, REVISIONS_SCHEMA, Report, SEND_SCHEMA,
    TRACE_SCHEMA,
};
use revgate::send::SendTally;
use revgate::target;
use revgate::trace::TraceView;
use revgate::verdict::{evidence, judge};

fn compare(args: &CompareArgs) -> Report {
    let client = Client::new(&args.imbh_url, args.imbh_ca_file.as_ref());
    let query = args.span_query();
    match imbh::poll(
        &client,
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
    let deadline = Instant::now() + args.timeout - imbh::closing_reserve(args.timeout);
    let client = Client::new(&args.imbh_url, args.imbh_ca_file.as_ref());
    match imbh::query_once(&client, &args.revision_query(), args.timeout) {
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
    let client = Client::new(&args.imbh_url, args.imbh_ca_file.as_ref());
    match imbh::observe_once(&client, &args.doctor_query(), args.timeout) {
        Ok(observed) => {
            let diagnosis = Diagnosis::of(&observed, &Check::all(args.run_id.is_some()));
            let report = report::doctor(&diagnosis);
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
    let client = Client::new(&args.imbh_url, args.imbh_ca_file.as_ref());
    let trace_id = args.trace_id.as_str();
    match imbh::query_trace(&client, &args.trace_query(), args.timeout) {
        Ok(spans) => {
            let view = TraceView::from_spans(args.trace_id.clone(), spans);
            if view.span_count == 0 {
                eprintln!("revgate: trace {trace_id}: no spans in IMBH");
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

fn main() -> ExitCode {
    let report = match Cli::parse_args().command {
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
        Command::Compare(args) => encode(compare(&args)),
        Command::Revisions(args) => encode(revisions(&args)),
        Command::Doctor(args) => encode(doctor(&args)),
        Command::Trace(args) => encode(trace(&args)),
        Command::Send(args) => encode(send(&args)),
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

fn encode(report: Report) -> (serde_json::Result<String>, u8) {
    (
        serde_json::to_string(&report.output),
        report.status.exit_code(),
    )
}
