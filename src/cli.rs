//! The argument boundary. Every value is parsed into a domain type here, once.

use std::num::NonZeroU64;
use std::time::Duration;

use clap::error::ErrorKind;
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};

use crate::domain::{DeploymentName, MaxDeltaPp, Namespace, Revision, Route, RunId};
use crate::imbh::SpanQuery;

#[derive(Debug, Parser)]
#[command(name = "revgate", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Compare the HTTP 5xx rate of a candidate revision against a baseline revision.
    Compare(Box<CompareArgs>),
    /// Print the JSON Schema of a command's output.
    Schema {
        #[arg(value_enum)]
        command: SchemaName,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum SchemaName {
    Compare,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum OutputFormat {
    Json,
}

fn parse_imbh_url(value: &str) -> Result<String, String> {
    match value.strip_prefix("http://") {
        Some(rest) if !rest.is_empty() => Ok(value.to_owned()),
        _ => Err("IMBH URL must start with http:// and name a host".to_owned()),
    }
}

const MAX_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

fn parse_timeout(value: &str) -> Result<Duration, String> {
    match humantime::parse_duration(value) {
        Ok(d) if d.is_zero() => Err("duration must be greater than zero".to_owned()),
        Ok(d) if d > MAX_TIMEOUT => Err("duration must be at most 24h".to_owned()),
        Ok(d) => Ok(d),
        Err(e) => Err(e.to_string()),
    }
}

#[derive(Debug, Args)]
pub struct CompareArgs {
    /// Base URL of imbhd.
    #[arg(long, env = "REVGATE_IMBH_URL", default_value = "http://127.0.0.1:4318", value_parser = parse_imbh_url)]
    pub imbh_url: String,
    /// Kubernetes namespace of the Deployment.
    #[arg(long)]
    pub namespace: Namespace,
    /// Name of the Deployment.
    #[arg(long)]
    pub deployment: DeploymentName,
    /// Test run ID recorded in the `revgate.run_id` span attribute.
    #[arg(long)]
    pub run_id: RunId,
    /// SERVER span name to compare, `{method} {http.route}`.
    #[arg(long)]
    pub route: Route,
    /// `pod-template-hash` of the baseline revision.
    #[arg(long)]
    pub baseline: Revision,
    /// `pod-template-hash` of the candidate revision.
    #[arg(long)]
    pub candidate: Revision,
    /// Spans each revision must report before the comparison is conclusive.
    #[arg(long)]
    pub expected_per_revision: NonZeroU64,
    /// Largest allowed increase of the 5xx rate, in percentage points.
    #[arg(long, default_value = "5")]
    pub max_delta_pp: MaxDeltaPp,
    /// Time limit for the whole command, such as `30s` or `2m`, at most `24h`.
    #[arg(long, default_value = "30s", value_parser = parse_timeout)]
    pub timeout: Duration,
    #[arg(long, default_value = "500ms", value_parser = parse_timeout, hide = true)]
    pub poll_interval: Duration,
    /// Output format.
    #[arg(long, value_enum, default_value = "json")]
    pub output: OutputFormat,
}

impl CompareArgs {
    pub fn span_query(&self) -> SpanQuery {
        SpanQuery {
            namespace: self.namespace.clone(),
            deployment: self.deployment.clone(),
            run_id: self.run_id.clone(),
            route: self.route.clone(),
            baseline: self.baseline.clone(),
            candidate: self.candidate.clone(),
        }
    }
}

impl Cli {
    /// Parses the process arguments, exiting with code 2 on any argument error.
    pub fn parse_args() -> Self {
        let cli = Self::parse();
        if let Command::Compare(args) = &cli.command {
            if args.baseline == args.candidate {
                Self::command()
                    .error(
                        ErrorKind::ArgumentConflict,
                        "--baseline and --candidate must name different revisions",
                    )
                    .exit();
            }
        }
        cli
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timeout_of_exactly_24_hours_is_the_longest_accepted() {
        assert_eq!(parse_timeout("24h"), Ok(Duration::from_secs(24 * 60 * 60)));
        assert!(parse_timeout("86401s").is_err());
    }
}
