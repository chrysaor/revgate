use std::io::{self, Write};
use std::process::ExitCode;

use rollout_check::cli::{Cli, Command, CompareArgs, SchemaName};
use rollout_check::imbh::{self, Client};
use rollout_check::report::{self, COMPARE_SCHEMA, Report};
use rollout_check::verdict::judge;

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
                observation.candidate_failures,
            );
            report::verdict(
                &verdict,
                &observation.baseline,
                &observation.candidate,
                args.expected_per_revision,
                args.max_delta_pp,
            )
        }
        Err(error) => {
            eprintln!("rollout-check: {error}");
            report::query_failed(&error)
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
                    eprintln!("rollout-check: cannot encode the report: {error}");
                    return ExitCode::FAILURE;
                }
            }
        }
    };
    if let Err(error) = write_stdout(&text) {
        eprintln!("rollout-check: cannot write to stdout: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::from(code)
}
