use std::io::{self, Write};
use std::process::ExitCode;

use revgate::cli::{Cli, Command, CompareArgs, SchemaName};
use revgate::imbh::{self, Client};
use revgate::report::{self, COMPARE_SCHEMA, EXIT_INTERNAL, Report};
use revgate::verdict::{evidence, judge};

fn compare(args: &CompareArgs) -> Report {
    let client = Client::new(&args.imbh_url);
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

fn write_stdout(text: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{text}")?;
    stdout.flush()
}

fn main() -> ExitCode {
    let (text, code) = match Cli::parse_args().command {
        Command::Schema {
            command: SchemaName::Compare,
        } => (COMPARE_SCHEMA.trim_end().to_owned(), 0),
        Command::Compare(args) => {
            let report = compare(&args);
            match serde_json::to_string(&report.output) {
                Ok(json) => (json, report.status.exit_code()),
                Err(error) => {
                    eprintln!("revgate: cannot encode the report: {error}");
                    return ExitCode::from(EXIT_INTERNAL);
                }
            }
        }
    };
    if let Err(error) = write_stdout(&text) {
        eprintln!("revgate: cannot write to stdout: {error}");
        return ExitCode::from(EXIT_INTERNAL);
    }
    ExitCode::from(code)
}
