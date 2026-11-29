use std::io::{self, Write};
use std::process::ExitCode;

use revgate::cli::{Cli, Command, CompareArgs, RevisionsArgs, SchemaName};
use revgate::domain::RevisionSummary;
use revgate::imbh::{self, Client};
use revgate::report::{self, COMPARE_SCHEMA, EXIT_INTERNAL, REVISIONS_SCHEMA, Report};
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
    let client = Client::new(&args.imbh_url, args.imbh_ca_file.as_ref());
    match imbh::query_once(&client, &args.revision_query(), args.timeout) {
        Ok(spans) => {
            let summaries = RevisionSummary::from_spans(&spans);
            eprintln!(
                "revgate: {} spans of {} revisions",
                spans.len(),
                summaries.len()
            );
            report::revisions(&summaries)
        }
        Err(error) => {
            eprintln!("revgate: {error}");
            report::query_failed(&error.to_string())
        }
    }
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
            };
            (Ok(schema.trim_end().to_owned()), 0)
        }
        Command::Compare(args) => encode(compare(&args)),
        Command::Revisions(args) => encode(revisions(&args)),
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
