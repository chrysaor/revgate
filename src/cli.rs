//! The argument boundary. Every value is parsed into a domain type here, once.

use std::ffi::OsStr;
use std::num::NonZeroU64;
use std::time::Duration;

use clap::builder::{FalseyValueParser, NonEmptyStringValueParser, TypedValueParser};
use clap::error::ErrorKind;
use clap::{ArgAction, Args, CommandFactory, Parser, Subcommand, ValueEnum};

use crate::clickhouse::{self, Login, Table};
use crate::domain::{
    DeploymentName, Identifier, MaxDeltaPp, Namespace, Revision, Route, RunId, TraceId,
};
use crate::store::{CaCertificates, DoctorQuery, RevisionQuery, SpanQuery, TraceQuery};
use crate::target::{Header, Plan, Url};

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
    /// List the revisions of a Deployment that served SERVER spans, oldest first.
    Revisions(RevisionsArgs),
    /// Check that the SERVER spans of a Deployment record what compare needs.
    Doctor(DoctorArgs),
    /// Print the spans and exception messages of one trace, such as a trace ID from the
    /// evidence of compare.
    Trace(TraceArgs),
    /// Send requests that carry a run ID to the app under test, and count the responses of
    /// each revision.
    Send(SendArgs),
    /// Print the JSON Schema of a command's output.
    Schema {
        #[arg(value_enum)]
        command: SchemaName,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum SchemaName {
    Compare,
    Revisions,
    Doctor,
    Trace,
    Send,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum OutputFormat {
    Json,
}

#[cfg(feature = "tls")]
const IMBH_URL_SCHEMES: &[&str] = &["http://", "https://"];
#[cfg(feature = "tls")]
const IMBH_URL_RULE: &str = "IMBH URL must start with http:// or https:// and name a host";
#[cfg(not(feature = "tls"))]
const IMBH_URL_SCHEMES: &[&str] = &["http://"];
#[cfg(not(feature = "tls"))]
const IMBH_URL_RULE: &str =
    "IMBH URL must start with http:// and name a host: this build of revgate has no TLS support";

fn parse_imbh_url(value: &str) -> Result<String, String> {
    match IMBH_URL_SCHEMES
        .iter()
        .find_map(|scheme| value.strip_prefix(scheme))
    {
        Some(host) if !host.is_empty() => Ok(value.to_owned()),
        _ => Err(IMBH_URL_RULE.to_owned()),
    }
}

const DEFAULT_IMBH_URL: &str = "http://127.0.0.1:4318";
const DEFAULT_CLICKHOUSE_URL: &str = "http://127.0.0.1:8123";

/// Parses `--clickhouse-url` into a `clickhouse::Url` with an error that does not repeat the
/// value, as the error of a `value_parser` function would.
#[derive(Debug, Clone, Copy)]
struct ClickHouseUrlParser;

impl TypedValueParser for ClickHouseUrlParser {
    type Value = clickhouse::Url;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        _arg: Option<&clap::Arg>,
        value: &OsStr,
    ) -> Result<Self::Value, clap::Error> {
        value
            .to_str()
            .ok_or("ClickHouse URL is not UTF-8")
            .and_then(str::parse)
            .map_err(|rule| {
                clap::Error::raw(ErrorKind::InvalidValue, format!("{rule}\n")).with_cmd(cmd)
            })
    }
}

/// A store of OpenTelemetry spans that revgate reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum StoreKind {
    /// imbhd, at `--imbh-url`.
    Imbh,
    /// The table of the OpenTelemetry Collector `clickhouse` exporter, at `--clickhouse-url`.
    Clickhouse,
}

/// Where the spans are read from.
#[derive(Debug, Args)]
pub struct StoreArgs {
    /// The store of the spans.
    #[arg(long, env = "REVGATE_STORE", value_enum, default_value_t = StoreKind::Imbh)]
    pub store: StoreKind,
    /// Base URL of imbhd, starting with `http://` or `https://`.
    #[arg(long, env = "REVGATE_IMBH_URL", default_value = DEFAULT_IMBH_URL, value_parser = parse_imbh_url)]
    pub imbh_url: String,
    /// PEM file of the CA certificates that an `https://` imbhd must chain to, at most 1 MiB.
    /// They replace the Mozilla root certificates built into revgate.
    #[arg(long, env = "REVGATE_IMBH_CA_FILE", value_name = "PATH", value_parser = CaCertificates::read)]
    pub imbh_ca_file: Option<CaCertificates>,
    /// Base URL of the ClickHouse HTTP interface, starting with `http://` or `https://`,
    /// without a user, a password, or a query. The user and the password come from
    /// `REVGATE_CLICKHOUSE_USER` and `REVGATE_CLICKHOUSE_PASSWORD` and travel in headers.
    #[arg(long, env = "REVGATE_CLICKHOUSE_URL", value_name = "URL", default_value = DEFAULT_CLICKHOUSE_URL, value_parser = ClickHouseUrlParser)]
    pub clickhouse_url: clickhouse::Url,
    /// PEM file of the CA certificates that an `https://` ClickHouse must chain to, at most
    /// 1 MiB. They replace the Mozilla root certificates built into revgate.
    #[arg(long, env = "REVGATE_CLICKHOUSE_CA_FILE", value_name = "PATH", value_parser = CaCertificates::read)]
    pub clickhouse_ca_file: Option<CaCertificates>,
    /// ClickHouse database of the span table, as the `database` setting of the exporter.
    #[arg(
        long,
        env = "REVGATE_CLICKHOUSE_DATABASE",
        value_name = "NAME",
        default_value = "otel"
    )]
    pub clickhouse_database: Identifier,
    /// ClickHouse span table, as the `traces_table_name` setting of the exporter.
    #[arg(
        long,
        env = "REVGATE_CLICKHOUSE_TABLE",
        value_name = "NAME",
        default_value = "otel_traces"
    )]
    pub clickhouse_table: Identifier,
    #[arg(skip)]
    pub clickhouse_login: Login,
}

impl StoreArgs {
    pub fn clickhouse_table(&self) -> Table {
        Table {
            database: self.clickhouse_database.clone(),
            table: self.clickhouse_table.clone(),
        }
    }
}

const MAX_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

const DURATION_UNITS: [(&str, u64); 4] = [("ms", 1), ("s", 1_000), ("m", 60_000), ("h", 3_600_000)];

/// Parses a whole number followed by one of `ms`, `s`, `m`, or `h`, such as
/// `500ms` or `2m`.
fn parse_duration(value: &str) -> Result<Duration, String> {
    let malformed = || "expected a whole number and a unit: ms, s, m, or h, such as 30s".to_owned();
    let digits_end = value
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(malformed)?;
    let (digits, unit) = value.split_at(digits_end);
    let millis_per_unit = DURATION_UNITS
        .iter()
        .find(|(name, _)| *name == unit)
        .map(|(_, millis)| *millis)
        .ok_or_else(malformed)?;
    if digits.is_empty() {
        return Err(malformed());
    }
    digits
        .parse::<u64>()
        .ok()
        .and_then(|count| count.checked_mul(millis_per_unit))
        .map(Duration::from_millis)
        .ok_or_else(|| "duration is too large".to_owned())
}

fn parse_timeout(value: &str) -> Result<Duration, String> {
    match parse_duration(value) {
        Ok(d) if d.is_zero() => Err("duration must be greater than zero".to_owned()),
        Ok(d) if d > MAX_TIMEOUT => Err("duration must be at most 24h".to_owned()),
        Ok(d) => Ok(d),
        Err(e) => Err(e),
    }
}

#[derive(Debug, Args)]
pub struct CompareArgs {
    #[command(flatten)]
    pub store: StoreArgs,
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
    /// Fewest spans each revision must report before the comparison is conclusive.
    #[arg(long)]
    pub expected_per_revision: NonZeroU64,
    /// Largest allowed increase of the 5xx rate, in percentage points, such as `5` or `0.25`,
    /// with at most 9 digits after the point.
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

#[derive(Debug, Args)]
pub struct RevisionsArgs {
    #[command(flatten)]
    pub store: StoreArgs,
    /// Kubernetes namespace of the Deployment.
    #[arg(long)]
    pub namespace: Namespace,
    /// Name of the Deployment.
    #[arg(long)]
    pub deployment: DeploymentName,
    /// Count only the spans of this test run, recorded in the `revgate.run_id` span attribute.
    #[arg(long)]
    pub run_id: Option<RunId>,
    /// Count only the SERVER spans with this name, `{method} {http.route}`.
    #[arg(long)]
    pub route: Option<Route>,
    /// Time limit for the whole command, such as `30s` or `2m`, at most `24h`.
    #[arg(long, default_value = "30s", value_parser = parse_timeout)]
    pub timeout: Duration,
    /// Also read the Deployment and its ReplicaSets from the Kubernetes API, and add the
    /// ReplicaSet revision, replicas, and ready replicas to each revision. Uses the current
    /// kubeconfig context, or the service account when revgate runs in a Pod. Needs a build
    /// with the `kubernetes` feature. `REVGATE_CLUSTER` set to `0`, `false`, `no`, `off`, or
    /// nothing leaves the mode off.
    #[arg(long, env = "REVGATE_CLUSTER", action = ArgAction::SetTrue, value_parser = FalseyValueParser::new())]
    pub cluster: bool,
    /// The kubeconfig context that `--cluster` uses in place of the current context.
    #[arg(long, value_name = "NAME", value_parser = NonEmptyStringValueParser::new())]
    pub kube_context: Option<String>,
}

impl RevisionsArgs {
    pub fn revision_query(&self) -> RevisionQuery {
        RevisionQuery {
            namespace: self.namespace.clone(),
            deployment: self.deployment.clone(),
            run_id: self.run_id.clone(),
            route: self.route.clone(),
        }
    }
}

#[derive(Debug, Args)]
pub struct DoctorArgs {
    #[command(flatten)]
    pub store: StoreArgs,
    /// Kubernetes namespace of the Deployment.
    #[arg(long)]
    pub namespace: Namespace,
    /// Name of the Deployment.
    #[arg(long)]
    pub deployment: DeploymentName,
    /// Test run ID that compare will take. Adds the run ID check and leaves out the spans of
    /// other runs.
    #[arg(long)]
    pub run_id: Option<RunId>,
    /// Check only the SERVER spans with this name, `{method} {http.route}`.
    #[arg(long)]
    pub route: Option<Route>,
    /// Time limit for the whole command, such as `30s` or `2m`, at most `24h`.
    #[arg(long, default_value = "30s", value_parser = parse_timeout)]
    pub timeout: Duration,
}

impl DoctorArgs {
    pub fn doctor_query(&self) -> DoctorQuery {
        DoctorQuery {
            namespace: self.namespace.clone(),
            deployment: self.deployment.clone(),
            run_id: self.run_id.clone(),
            route: self.route.clone(),
        }
    }
}

#[derive(Debug, Args)]
pub struct TraceArgs {
    /// The trace ID: 32 hexadecimal digits.
    pub trace_id: TraceId,
    #[command(flatten)]
    pub store: StoreArgs,
    /// Time limit for the whole command, such as `30s` or `2m`, at most `24h`.
    #[arg(long, default_value = "30s", value_parser = parse_timeout)]
    pub timeout: Duration,
}

impl TraceArgs {
    pub fn trace_query(&self) -> TraceQuery {
        TraceQuery {
            trace_id: self.trace_id.clone(),
        }
    }
}

/// An HTTP method that `send` uses.
#[derive(Debug, Clone, Copy, ValueEnum)]
#[value(rename_all = "UPPER")]
pub enum HttpMethod {
    Get,
    Head,
    Post,
    Put,
    Patch,
    Delete,
    Options,
}

impl HttpMethod {
    fn method(self) -> ureq::http::Method {
        use ureq::http::Method;
        match self {
            HttpMethod::Get => Method::GET,
            HttpMethod::Head => Method::HEAD,
            HttpMethod::Post => Method::POST,
            HttpMethod::Put => Method::PUT,
            HttpMethod::Patch => Method::PATCH,
            HttpMethod::Delete => Method::DELETE,
            HttpMethod::Options => Method::OPTIONS,
        }
    }
}

#[derive(Debug, Args)]
pub struct SendArgs {
    /// URL of the app under test, starting with `http://` or `https://`. Every request goes
    /// to it, and a redirect is counted, not followed.
    #[arg(long, value_parser = Url::parse)]
    pub url: Url,
    /// The run ID that every request carries in the `x-revgate-run-id` header. Give
    /// compare the same `--run-id`.
    #[arg(long)]
    pub run_id: RunId,
    /// How many requests to send, from 1 to 100000.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=100_000))]
    pub count: u64,
    /// HTTP method of every request. No request has a body.
    #[arg(long, value_enum, ignore_case = true, default_value_t = HttpMethod::Get)]
    pub method: HttpMethod,
    /// A header that every request carries, as `name=value`. Repeat it for more headers.
    /// revgate sets `x-revgate-run-id` and `traceparent` itself.
    #[arg(long = "header", value_name = "NAME=VALUE", value_parser = Header::parse)]
    pub headers: Vec<Header>,
    /// How many requests are in flight at once, from 1 to 64.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..=64))]
    pub concurrency: u64,
    /// Time limit for the whole command, such as `30s` or `2m`, at most `24h`. No request
    /// starts after it runs out.
    #[arg(long, default_value = "30s", value_parser = parse_timeout)]
    pub timeout: Duration,
}

impl SendArgs {
    pub fn plan(&self) -> Plan {
        Plan {
            url: self.url.clone(),
            method: self.method.method(),
            headers: self.headers.clone(),
            run_id: self.run_id.clone(),
            count: self.count,
            concurrency: self.concurrency,
        }
    }
}

const KUBERNETES: bool = cfg!(feature = "kubernetes");

impl Command {
    fn store_mut(&mut self) -> Option<&mut StoreArgs> {
        match self {
            Self::Compare(args) => Some(&mut args.store),
            Self::Revisions(args) => Some(&mut args.store),
            Self::Doctor(args) => Some(&mut args.store),
            Self::Trace(args) => Some(&mut args.store),
            Self::Send(_) | Self::Schema { .. } => None,
        }
    }
}

impl Cli {
    /// Parses the process arguments, exiting with code 2 on any argument error.
    pub fn parse_args() -> Self {
        let mut cli = Self::parse();
        if let Some(store) = cli.command.store_mut()
            && store.store == StoreKind::Clickhouse
        {
            match Login::from_env() {
                Ok(login) => store.clickhouse_login = login,
                Err(message) => Self::command()
                    .error(ErrorKind::InvalidValue, message)
                    .exit(),
            }
        }
        if let Command::Revisions(args) = &cli.command {
            if args.cluster && !KUBERNETES {
                Self::command()
                    .error(
                        ErrorKind::InvalidValue,
                        "--cluster and REVGATE_CLUSTER need the Kubernetes mode: this build of revgate has no Kubernetes support",
                    )
                    .exit();
            }
            if args.kube_context.is_some() && !args.cluster {
                Self::command()
                    .error(
                        ErrorKind::MissingRequiredArgument,
                        "--kube-context needs --cluster or REVGATE_CLUSTER",
                    )
                    .exit();
            }
        }
        if let Command::Compare(args) = &cli.command
            && args.baseline == args.candidate
        {
            Self::command()
                .error(
                    ErrorKind::ArgumentConflict,
                    "--baseline and --candidate must name different revisions",
                )
                .exit();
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

    #[test]
    fn a_duration_is_a_whole_number_and_one_unit() {
        assert_eq!(parse_duration("500ms"), Ok(Duration::from_millis(500)));
        assert_eq!(parse_duration("30s"), Ok(Duration::from_secs(30)));
        assert_eq!(parse_duration("2m"), Ok(Duration::from_secs(120)));
        assert_eq!(parse_duration("24h"), Ok(Duration::from_secs(86400)));
        assert_eq!(parse_duration("0s"), Ok(Duration::ZERO));
    }

    #[test]
    fn other_spellings_of_a_duration_are_errors() {
        for value in [
            "", "30", "s", "ms", "soon", "1.5s", "1h 30m", "1h30m", "-1s", "+5s", "30 s", " 30s",
            "30s ", "30S", "30sec", "3d", "٣s",
        ] {
            assert!(parse_duration(value).is_err(), "{value:?} was accepted");
        }
    }

    #[test]
    fn a_duration_too_large_to_hold_is_an_error() {
        assert!(parse_duration("18446744073709551616s").is_err());
        assert!(parse_duration("18446744073709551615h").is_err());
        assert!(parse_duration("18446744073709551615m").is_err());
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;
    use proptest::test_runner::Config;

    use super::*;

    fn config() -> Config {
        Config {
            failure_persistence: None,
            ..Config::default()
        }
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn a_number_and_a_unit_parse_to_that_many_units(
            n in 0u64..=4_000_000,
            (suffix, millis) in prop::sample::select(vec![("ms", 1u64), ("s", 1000), ("m", 60_000), ("h", 3_600_000)]),
        ) {
            prop_assert_eq!(
                parse_duration(&format!("{n}{suffix}")),
                Ok(Duration::from_millis(n * millis))
            );
        }

        #[test]
        fn any_text_parses_or_fails_without_a_panic(value in ".{0,24}") {
            let _ = parse_duration(&value);
        }

        #[test]
        fn an_accepted_duration_is_digits_then_a_unit(value in "[0-9a-z +.-]{0,8}") {
            if parse_duration(&value).is_ok() {
                let digits = value.trim_end_matches(|c: char| c.is_ascii_lowercase());
                prop_assert!(!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()));
                prop_assert!(["ms", "s", "m", "h"].contains(&value.trim_start_matches(|c: char| c.is_ascii_digit())));
            }
        }
    }
}
