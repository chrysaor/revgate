//! The argument boundary. Every value is parsed into a domain type here, once.

use std::ffi::{OsStr, OsString};
use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::builder::{FalseyValueParser, NonEmptyStringValueParser, StyledStr, TypedValueParser};
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::parser::ValueSource;
use clap::{
    ArgAction, ArgMatches, Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum,
};
use clap_complete::shells;

use crate::clickhouse::{self, Login, Table};
use crate::domain::{
    AttributeName, AttributeNames, DeploymentName, Identifier, LiveWindow, MaxDeltaPp,
    MaxP95IncreasePct, Namespace, REVISION_ATTRIBUTE, RUN_ID_ATTRIBUTE, Revision, Route, Routes,
    RunId, STATUS_ATTRIBUTE, Timestamp, TraceId,
};
#[cfg(feature = "mcp")]
use crate::mcp;
use crate::report::text::{Rerun, StoreFlag};
use crate::store::{
    CaCertificates, DoctorQuery, DurationColumn, RevisionQuery, SpanQuery, TraceQuery,
};
use crate::target::{Header, Plan, Url};
use crate::tempo;

#[derive(Debug, Parser)]
#[command(name = "revgate", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
    /// The arguments of this run that the text output repeats in the commands to run next.
    #[arg(skip)]
    pub rerun: Rerun,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    #[cfg(feature = "policy")]
    /// Validate stdin offline. With --evaluate supply one policy line followed by evidence JSON.
    Policy {
        #[arg(long)]
        evaluate: bool,
        #[arg(long)]
        yaml: bool,
    },
    /// Compare a finite v2 NDJSON run from stdin, a file or mounted logs.
    Pipeline(PipelineArgs),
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
    /// Judge the rollout in progress of a Deployment and act on it: send test requests to its
    /// Service, compare the revision of the Deployment against the highest lower revision that
    /// still has replicas, then resume the rollout on `pass`, put the Pod template of the
    /// baseline back on `regression`, and change nothing on any other result. Needs a build
    /// with the `kubernetes` feature, and RBAC to get and update the Deployment and to list
    /// its ReplicaSets.
    Gate(Box<GateArgs>),
    /// Print a command output schema or the pipeline producer schema.
    Schema {
        #[arg(value_enum)]
        command: SchemaName,
    },
    /// Print the tab completion script of a shell, made from these commands and flags.
    Completions {
        #[arg(value_enum)]
        shell: CompletionShell,
    },
    /// Serve compare, revisions, doctor, and trace as MCP tools over stdio, reading the store
    /// that these flags name. Needs a build with the `mcp` feature.
    Mcp(McpArgs),
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum SchemaName {
    #[cfg(feature = "policy")]
    Policy,
    Pipeline,
    Compare,
    Revisions,
    Doctor,
    Trace,
    Send,
}

/// A shell that `completions` writes a script for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

impl CompletionShell {
    /// The completion script of this shell, generated from the clap definition of `revgate`.
    pub fn script(self) -> String {
        let mut command = Cli::command();
        let name = command.get_name().to_owned();
        let mut script = Vec::new();
        match self {
            Self::Bash => clap_complete::generate(shells::Bash, &mut command, name, &mut script),
            Self::Zsh => clap_complete::generate(shells::Zsh, &mut command, name, &mut script),
            Self::Fish => clap_complete::generate(shells::Fish, &mut command, name, &mut script),
        }
        String::from_utf8_lossy(&script).into_owned()
    }
}

/// How a command writes its report to stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    /// Text when stdout is a terminal, JSON otherwise.
    Auto,
    /// One JSON object, the contract of the schema.
    Json,
    /// Lines for a person to read, with the commands to run next.
    Text,
    /// The text in a Markdown code block under the status in bold, for a CI summary or a pull
    /// request comment.
    Markdown,
}

impl OutputFormat {
    /// The rendering of the report: text on a terminal for `auto`, and color only when the
    /// text goes to a terminal and the environment allows color.
    pub fn rendering(self, terminal: bool, color_allowed: bool) -> Rendering {
        let text = Rendering::Text {
            color: terminal && color_allowed,
        };
        match self {
            OutputFormat::Json => Rendering::Json,
            OutputFormat::Text => text,
            OutputFormat::Markdown => Rendering::Markdown,
            OutputFormat::Auto if terminal => text,
            OutputFormat::Auto => Rendering::Json,
        }
    }
}

/// Where `compare` counts the requests of each revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RateFrom {
    /// The spans of the run, one request each.
    Spans,
    /// The cumulative histogram `http.server.request.duration` of HTTP request metrics, in the
    /// window of the spans of the run. The spans still give the evidence and the latency. Needs
    /// `--store imbh`.
    Metrics,
}

/// How the report reaches stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rendering {
    Json,
    Text { color: bool },
    Markdown,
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
const DEFAULT_TEMPO_URL: &str = "http://127.0.0.1:3200";

/// Parses the URL of a store, `--clickhouse-url` or `--tempo-url`, with an error that does not
/// repeat the value, as the error of a `value_parser` function would.
#[derive(Debug, Clone, Copy)]
struct SecretUrlParser<T>(PhantomData<fn() -> T>);

impl<T: FromStr<Err = &'static str> + Clone + Send + Sync + 'static> TypedValueParser
    for SecretUrlParser<T>
{
    type Value = T;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        _arg: Option<&clap::Arg>,
        value: &OsStr,
    ) -> Result<Self::Value, clap::Error> {
        value
            .to_str()
            .ok_or("URL is not UTF-8")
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
    /// Grafana Tempo, at `--tempo-url`.
    Tempo,
}

/// Where the spans are read from, and which of their attributes hold the revision, the run
/// ID, and the status.
#[derive(Debug, Clone, Args)]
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
    #[arg(long, env = "REVGATE_CLICKHOUSE_URL", value_name = "URL", default_value = DEFAULT_CLICKHOUSE_URL, value_parser = SecretUrlParser::<clickhouse::Url>(PhantomData))]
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
    /// Base URL of the Tempo HTTP API, starting with `http://` or `https://`.
    #[arg(long, env = "REVGATE_TEMPO_URL", value_name = "URL", default_value = DEFAULT_TEMPO_URL, value_parser = SecretUrlParser::<tempo::Url>(PhantomData))]
    pub tempo_url: tempo::Url,
    /// PEM file of the CA certificates that an `https://` Tempo must chain to, at most 1 MiB.
    /// They replace the Mozilla root certificates built into revgate.
    #[arg(long, env = "REVGATE_TEMPO_CA_FILE", value_name = "PATH", value_parser = CaCertificates::read)]
    pub tempo_ca_file: Option<CaCertificates>,
    /// How far back a Tempo search looks from now, at least 1s and at most 168h, the longest
    /// search that Tempo takes.
    #[arg(long, env = "REVGATE_TEMPO_WINDOW", value_name = "DURATION", default_value = "1h", value_parser = parse_tempo_window)]
    pub tempo_window: Duration,
    /// Resource attribute that holds the revision of a span, such as the `pod-template-hash`
    /// label that the Collector `k8s_attributes` processor adds to the spans of a Pod.
    #[arg(long, env = "REVGATE_REVISION_ATTRIBUTE", value_name = "NAME", default_value = REVISION_ATTRIBUTE)]
    pub revision_attribute: AttributeName,
    /// Span attribute that holds the run ID of a request, a string. A captured request header
    /// such as http.request.header.x-revgate-run-id holds a list, so the Collector copies it to
    /// a string attribute first.
    #[arg(long, env = "REVGATE_RUN_ID_ATTRIBUTE", value_name = "NAME", default_value = RUN_ID_ATTRIBUTE, value_parser = parse_run_id_attribute)]
    pub run_id_attribute: AttributeName,
    /// Span attribute that holds the HTTP status code of a request, a number or a numeric
    /// string.
    #[arg(long, env = "REVGATE_STATUS_ATTRIBUTE", value_name = "NAME", default_value = STATUS_ATTRIBUTE)]
    pub status_attribute: AttributeName,
}

impl StoreArgs {
    pub fn clickhouse_table(&self) -> Table {
        Table {
            database: self.clickhouse_database.clone(),
            table: self.clickhouse_table.clone(),
        }
    }

    pub fn attributes(&self) -> AttributeNames {
        AttributeNames {
            revision: self.revision_attribute.clone(),
            run_id: self.run_id_attribute.clone(),
            status: self.status_attribute.clone(),
        }
    }
}

const MAX_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

const DURATION_UNITS: [(&str, u64); 4] = [("ms", 1), ("s", 1_000), ("m", 60_000), ("h", 3_600_000)];

/// The prefix of the attributes in which OpenTelemetry instrumentation records a captured
/// request header. Their value is a list of strings.
const REQUEST_HEADER_PREFIX: &str = "http.request.header.";

fn parse_run_id_attribute(value: &str) -> Result<AttributeName, String> {
    if value.starts_with(REQUEST_HEADER_PREFIX) {
        return Err(format!(
            "an {REQUEST_HEADER_PREFIX}* attribute holds a list of strings and never equals --run-id: \
             copy its first element to a string attribute such as {RUN_ID_ATTRIBUTE} with the \
             transform processor of the Collector"
        ));
    }
    value.parse()
}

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

const MAX_TEMPO_WINDOW: Duration = Duration::from_secs(168 * 3600);

fn parse_tempo_window(value: &str) -> Result<Duration, String> {
    match parse_duration(value)? {
        d if d < Duration::from_secs(1) => Err("duration must be at least 1s".to_owned()),
        d if d > MAX_TEMPO_WINDOW => Err("duration must be at most 168h".to_owned()),
        d => Ok(d),
    }
}

fn parse_live(value: &str) -> Result<Duration, String> {
    match parse_timeout(value) {
        Ok(d) if d < Duration::from_secs(1) => Err("duration must be at least 1s".to_owned()),
        other => other,
    }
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
struct RouteFlags {
    /// SERVER span name to compare, `{method} {http.route}`. Give the flag up to 32 times to
    /// judge each route with one query: the status is then the worst status of the routes.
    #[arg(long, required = true)]
    route: Vec<Route>,
}

/// `--route` given one or more times, checked by `Routes::new`.
impl Args for Routes {
    fn augment_args(cmd: clap::Command) -> clap::Command {
        RouteFlags::augment_args(cmd)
    }

    fn augment_args_for_update(cmd: clap::Command) -> clap::Command {
        RouteFlags::augment_args_for_update(cmd)
    }
}

impl FromArgMatches for Routes {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let flags = RouteFlags::from_arg_matches(matches)?;
        Routes::new(flags.route)
            .map_err(|message| clap::Error::raw(ErrorKind::ValueValidation, format!("{message}\n")))
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

/// The flags of the Kubernetes mode, which `compare` and `revisions` share.
#[derive(Debug, Clone, Args)]
pub struct ClusterArgs {
    /// Also read the Deployment and its ReplicaSets from the Kubernetes API. `revisions` adds
    /// the ReplicaSet revision, replicas, and ready replicas to each revision. `compare` adds
    /// the ReplicaSet of each side, and without `--baseline` and `--candidate` judges the
    /// rollout in progress: the ReplicaSet of the revision of the Deployment against the one
    /// of the highest lower revision that still has replicas. Uses the current kubeconfig
    /// context, or the service account when revgate runs in a Pod. Needs a build with the
    /// `kubernetes` feature. `REVGATE_CLUSTER` set to `0`, `false`, `no`, `off`, or nothing
    /// leaves the mode off.
    #[arg(long, env = "REVGATE_CLUSTER", action = ArgAction::SetTrue, value_parser = FalseyValueParser::new())]
    pub cluster: bool,
    /// The kubeconfig context that `--cluster` uses in place of the current context.
    #[arg(long, value_name = "NAME", value_parser = NonEmptyStringValueParser::new())]
    pub kube_context: Option<String>,
}

#[derive(Debug, Args)]
pub struct CompareArgs {
    /// Match every span to a reply recorded by send for this run.
    #[arg(long, requires = "run_id", conflicts_with = "rate_from")]
    pub probe_file: Option<std::path::PathBuf>,
    #[command(flatten)]
    pub store: StoreArgs,
    /// Kubernetes namespace of the Deployment.
    #[arg(long)]
    pub namespace: Namespace,
    /// Name of the Deployment.
    #[arg(long)]
    pub deployment: DeploymentName,
    /// Test run ID recorded in the `revgate.run_id` span attribute. Required unless `--live`
    /// judges live traffic.
    #[arg(long, required_unless_present = "live", conflicts_with = "live")]
    pub run_id: Option<RunId>,
    /// Judge the live traffic of both revisions over this duration, such as `10m`, from `1s`
    /// to `24h`, in place of a test run. Only IMBH also reads failed candidate spans.
    /// Use IMBH or an explicit aligned metrics source.
    #[arg(long, value_name = "DURATION", value_parser = parse_live, conflicts_with = "max_p95_increase_pct")]
    pub live: Option<Duration>,
    /// ClickHouse table of aligned minute counters for --store clickhouse --live.
    #[arg(long,requires_all=["live","until","baseline_pods","candidate_pods"],conflicts_with_all=["prometheus_url","imbh_url","imbh_ca_file","rate_from","clickhouse_table","tempo_url"])]
    pub clickhouse_metrics_table: Option<Identifier>,
    /// Read aligned minute counters from this Prometheus origin without traces.
    #[arg(long,requires_all=["live","until","baseline_pods","candidate_pods"],conflicts_with_all=["imbh_url","imbh_ca_file","rate_from","clickhouse_url","tempo_url"],value_parser=SecretUrlParser::<crate::aligned::Endpoint>(PhantomData))]
    pub prometheus_url: Option<crate::aligned::Endpoint>,
    /// Exact classic histogram deadline in milliseconds.
    #[arg(long,requires_all=["live","min_within_pct"],conflicts_with="strict")]
    pub deadline_ms: Option<NonZeroU64>,
    /// Minimum percentage of candidate requests within the deadline.
    #[arg(long, requires = "deadline_ms")]
    pub min_within_pct: Option<crate::domain::Percentage>,
    /// Comma-separated expected baseline pod UIDs.
    #[arg(long, requires = "live")]
    pub baseline_pods: Option<crate::aligned::Pods>,
    /// Comma-separated expected candidate pod UIDs.
    #[arg(long, requires = "live")]
    pub candidate_pods: Option<crate::aligned::Pods>,
    /// The end of the window of `--live`, an RFC 3339 time with an offset such as
    /// `2026-12-05T10:00:00+09:00`. Without it, the window ends when the command starts.
    #[arg(long, value_name = "TIME")]
    pub until: Option<Timestamp>,
    #[command(flatten)]
    pub routes: Routes,
    /// `pod-template-hash` of the baseline revision. Required with `--candidate`, unless
    /// `--cluster` takes both from the rollout in progress.
    #[arg(long)]
    pub baseline: Option<Revision>,
    /// `pod-template-hash` of the candidate revision. Required with `--baseline`, unless
    /// `--cluster` takes both from the rollout in progress.
    #[arg(long)]
    pub candidate: Option<Revision>,
    /// Fewest spans each revision must report on each route before the comparison of the route
    /// is conclusive, or fewest requests with `--rate-from metrics` and `--live`.
    #[arg(long)]
    pub expected_per_revision: NonZeroU64,
    /// Largest allowed increase of the 5xx rate, in percentage points, such as `5` or `0.25`,
    /// with at most 9 digits after the point.
    #[arg(long, default_value = "5")]
    pub max_delta_pp: MaxDeltaPp,
    /// Require one-sided 95% support at a single fixed look.
    #[arg(long, conflicts_with = "max_p95_increase_pct")]
    pub strict: bool,
    /// Inclusive HTTP 5xx percentage ceiling on each route.
    #[arg(long = "max-5xx-pct", conflicts_with = "max_p95_increase_pct")]
    pub ceiling: Option<crate::domain::Percentage>,
    /// Apply the ceiling to the candidate (default) or both revisions.
    #[arg(long, requires="ceiling",value_parser=["candidate","both"])]
    pub ceiling_scope: Option<String>,
    /// Largest allowed increase of the p95 latency of the spans without a 5xx on each route,
    /// in percent of the baseline p95, such as `20` or `12.5`, with at most 9 digits after the
    /// point. Alone this retains the legacy small-sample warning.
    #[arg(long)]
    pub max_p95_increase_pct: Option<MaxP95IncreasePct>,
    /// Require p95 with at least 72 non-5xx observations per revision and route.
    #[arg(long, conflicts_with_all=["max_p95_increase_pct","report_p95_increase_pct"])]
    pub require_p95_increase_pct: Option<MaxP95IncreasePct>,
    /// Report p95 against this percentage without blocking promotion.
    #[arg(long, conflicts_with = "max_p95_increase_pct")]
    pub report_p95_increase_pct: Option<MaxP95IncreasePct>,
    /// Require p99 with at least 368 non-5xx observations per revision and route.
    #[arg(long, conflicts_with="report_p99_increase_pct", value_parser=parse_p99)]
    pub max_p99_increase_pct: Option<MaxP95IncreasePct>,
    /// Report p99 against this percentage without blocking promotion.
    #[arg(long, value_parser=parse_p99)]
    pub report_p99_increase_pct: Option<MaxP95IncreasePct>,
    /// Time limit for the whole command, such as `30s` or `2m`, at most `24h`.
    #[arg(long, default_value = "30s", value_parser = parse_timeout)]
    pub timeout: Duration,
    /// Where the requests of each revision are counted: `spans`, or `metrics` when a sampler
    /// keeps only some of the spans.
    #[arg(long, env = "REVGATE_RATE_FROM", value_enum, default_value_t = RateFrom::Spans)]
    pub rate_from: RateFrom,
    #[arg(long, default_value = "500ms", value_parser = parse_timeout, hide = true)]
    pub poll_interval: Duration,
    #[command(flatten)]
    pub kubernetes: ClusterArgs,
    /// Output format: `text` for a person, `json` for a program, or `auto`, which is `text`
    /// when stdout is a terminal and `json` otherwise.
    #[arg(long, env = "REVGATE_OUTPUT", value_enum, default_value_t = OutputFormat::Auto)]
    pub output: OutputFormat,
}

fn parse_p99(raw: &str) -> Result<MaxP95IncreasePct, String> {
    raw.parse::<MaxP95IncreasePct>()
        .map_err(|e| e.replacen("p95", "p99", 1))
}

impl CompareArgs {
    pub fn percentiles(&self) -> Option<crate::verdict::Percentiles> {
        let p99 = self.max_p99_increase_pct.or(self.report_p99_increase_pct);
        let p95 = self
            .require_p95_increase_pct
            .or(self.report_p95_increase_pct);
        (p99.is_some() || p95.is_some()).then(|| crate::verdict::Percentiles {
            p95: p95.map(|limit| (limit, self.report_p95_increase_pct.is_none())),
            p99: p99.map(|limit| (limit, self.report_p99_increase_pct.is_none())),
        })
    }

    /// The revisions given on the command line, which `Cli` checks are both given or both
    /// left out.
    pub fn given(&self) -> Option<(Revision, Revision)> {
        self.baseline.clone().zip(self.candidate.clone())
    }

    /// What `compare` judges: the test run of `--run-id`, or the window of `--live` that
    /// ends at `--until` or at `now`.
    pub fn sample(&self, now: Timestamp) -> Result<Sample, String> {
        match (&self.run_id, self.live) {
            (Some(run_id), None) => Ok(Sample::Run(run_id.clone())),
            (None, Some(length)) => {
                let end = self.until.unwrap_or(now);
                if end > now {
                    return Err("--until is in the future".to_owned());
                }
                u64::try_from(length.as_nanos())
                    .ok()
                    .and_then(|length| LiveWindow::ending(end, length))
                    .map(Sample::Live)
                    .ok_or_else(|| "the window starts before 1677".to_owned())
            }
            _ => Err("give --run-id or --live".to_owned()),
        }
    }

    /// The query of the spans of `run_id` of `baseline` and `candidate`.
    pub fn span_query(&self, run_id: RunId, baseline: Revision, candidate: Revision) -> SpanQuery {
        SpanQuery {
            namespace: self.namespace.clone(),
            deployment: self.deployment.clone(),
            run_id,
            routes: self.routes.clone(),
            baseline,
            candidate,
            durations: if self.max_p95_increase_pct.is_some() || self.percentiles().is_some() {
                DurationColumn::Read
            } else {
                DurationColumn::Skip
            },
        }
    }
}

/// What `compare` judges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sample {
    /// The spans of one test run.
    Run(RunId),
    /// The live traffic of a time window.
    Live(LiveWindow),
}

/// The flags of `gate`.
#[derive(Debug, Args)]
pub struct GateArgs {
    #[command(flatten)]
    pub store: StoreArgs,
    /// Kubernetes namespace of the Deployment.
    #[arg(long)]
    pub namespace: Namespace,
    /// Name of the Deployment whose rollout is in progress.
    #[arg(long)]
    pub deployment: DeploymentName,
    #[command(flatten)]
    pub routes: Routes,
    /// URL of the Service that both revisions serve, starting with `http://` or `https://`.
    /// Every test request goes to it, and a redirect is counted, not followed.
    #[arg(long, value_parser = Url::parse)]
    pub url: Url,
    /// How many test requests to send, from 1 to 100000.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=100_000))]
    pub count: u64,
    /// How many test requests are in flight at once, from 1 to 64.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..=64))]
    pub concurrency: u64,
    /// The run ID that every test request carries in the `x-revgate-run-id` header, and that
    /// compare reads from the `revgate.run_id` span attribute.
    #[arg(long)]
    pub run_id: RunId,
    /// Fewest spans each revision must report on each route before the comparison of the route
    /// is conclusive.
    #[arg(long)]
    pub expected_per_revision: NonZeroU64,
    /// Largest allowed increase of the 5xx rate, in percentage points, such as `5` or `0.25`,
    /// with at most 9 digits after the point.
    #[arg(long, default_value = "5")]
    pub max_delta_pp: MaxDeltaPp,
    /// Require one-sided 95% support at a single fixed look.
    #[arg(long, conflicts_with = "max_p95_increase_pct")]
    pub strict: bool,
    /// Largest allowed increase of the p95 latency of the spans without a 5xx on each route,
    /// in percent of the baseline p95, such as `20` or `12.5`, with at most 9 digits after the
    /// point. Without it, latency is not judged.
    #[arg(long)]
    pub max_p95_increase_pct: Option<MaxP95IncreasePct>,
    /// Judge the rollout and name the action, but write nothing to the Deployment.
    #[arg(long)]
    pub dry_run: bool,
    /// Time limit for the whole command, such as `2m`, at most `24h`. The test requests stop at
    /// half of it, compare stops at nine tenths, and the change of the Deployment uses the
    /// rest.
    #[arg(long, default_value = "2m", value_parser = parse_timeout)]
    pub timeout: Duration,
    #[arg(long, default_value = "500ms", value_parser = parse_timeout, hide = true)]
    pub poll_interval: Duration,
    /// The kubeconfig context to use in place of the current context.
    #[arg(long, value_name = "NAME", value_parser = NonEmptyStringValueParser::new())]
    pub kube_context: Option<String>,
    /// Output format: `text` for a person, `json` for a program, or `auto`, which is `text`
    /// when stdout is a terminal and `json` otherwise.
    #[arg(long, env = "REVGATE_OUTPUT", value_enum, default_value_t = OutputFormat::Auto)]
    pub output: OutputFormat,
}

impl GateArgs {
    /// The requests that `gate` sends to the Service.
    pub fn plan(&self) -> Plan {
        Plan {
            url: self.url.clone(),
            method: HttpMethod::Get.method(),
            headers: Vec::new(),
            run_id: self.run_id.clone(),
            count: self.count,
            concurrency: self.concurrency,
        }
    }

    /// The query of the spans of `baseline` and `candidate`.
    pub fn span_query(&self, baseline: Revision, candidate: Revision) -> SpanQuery {
        SpanQuery {
            namespace: self.namespace.clone(),
            deployment: self.deployment.clone(),
            run_id: self.run_id.clone(),
            routes: self.routes.clone(),
            baseline,
            candidate,
            durations: match self.max_p95_increase_pct {
                Some(_) => DurationColumn::Read,
                None => DurationColumn::Skip,
            },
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
    #[command(flatten)]
    pub kubernetes: ClusterArgs,
    /// Output format: `text` for a person, `json` for a program, or `auto`, which is `text`
    /// when stdout is a terminal and `json` otherwise.
    #[arg(long, env = "REVGATE_OUTPUT", value_enum, default_value_t = OutputFormat::Auto)]
    pub output: OutputFormat,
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
    /// Output format: `text` for a person, `json` for a program, or `auto`, which is `text`
    /// when stdout is a terminal and `json` otherwise.
    #[arg(long, env = "REVGATE_OUTPUT", value_enum, default_value_t = OutputFormat::Auto)]
    pub output: OutputFormat,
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
    /// Output format: `text` for a person, `json` for a program, or `auto`, which is `text`
    /// when stdout is a terminal and `json` otherwise.
    #[arg(long, env = "REVGATE_OUTPUT", value_enum, default_value_t = OutputFormat::Auto)]
    pub output: OutputFormat,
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
    /// Create a file of trace IDs, revision headers and HTTP statuses for compare.
    #[arg(long)]
    pub probe_file: Option<std::path::PathBuf>,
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
    /// Output format: `text` for a person, `json` for a program, or `auto`, which is `text`
    /// when stdout is a terminal and `json` otherwise.
    #[arg(long, env = "REVGATE_OUTPUT", value_enum, default_value_t = OutputFormat::Auto)]
    pub output: OutputFormat,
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

/// The flags of `mcp`: the trace store of every tool call, fixed when the server starts.
#[derive(Debug, Args)]
pub struct McpArgs {
    #[cfg(feature = "policy")]
    /// Provide offline policy evaluation with inline JSON. No file paths are accepted.
    #[arg(long)]
    pub policy_tool: bool,
    #[command(flatten)]
    pub store: StoreArgs,
}

/// The time of the clock of this host.
pub fn now() -> Timestamp {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_nanos()).unwrap_or(i64::MAX)
        });
    Timestamp::from_unix_nanos(since)
}

const KUBERNETES: bool = cfg!(feature = "kubernetes");
/// The argument error of the Kubernetes mode in a build without the `kubernetes` feature.
const NO_KUBERNETES: &str = "--cluster and REVGATE_CLUSTER need the Kubernetes mode: this build of revgate has no Kubernetes support";

impl Command {
    /// Checks the metric source, replica inventory and live window before any query.
    fn check_metrics(&self, now: Timestamp) -> Result<(), clap::Error> {
        let Self::Compare(args) = self else {
            return Ok(());
        };
        let conflict = |message| Cli::command().error(ErrorKind::ArgumentConflict, message);
        if args.percentiles().is_some() && args.rate_from == RateFrom::Metrics {
            return Err(conflict(
                "tagged percentile checks require --rate-from spans",
            ));
        }
        let ch = args.clickhouse_metrics_table.is_some();
        if args.live.is_some()
            && args.percentiles().is_some()
            && !ch
            && args.prometheus_url.is_none()
        {
            return Err(conflict(
                "live percentiles need aligned Prometheus or ClickHouse histograms",
            ));
        }
        if ch && args.store.store != StoreKind::Clickhouse {
            return Err(conflict(
                "--clickhouse-metrics-table needs --store clickhouse",
            ));
        }
        if ch
            && args
                .store
                .clickhouse_url
                .as_str()
                .parse::<crate::aligned::Endpoint>()
                .is_err()
        {
            return Err(conflict(
                "ClickHouse metrics require an HTTPS origin or loopback HTTP origin",
            ));
        }
        if !ch
            && args.prometheus_url.is_none()
            && (args.baseline_pods.is_some()
                || args.candidate_pods.is_some()
                || args.deadline_ms.is_some())
        {
            return Err(conflict(
                "pod sets and deadlines need an aligned metrics source",
            ));
        }
        if args.deadline_ms.is_some_and(|ms| ms.get() == u64::MAX) {
            return Err(conflict("deadline must be below the infinite bucket"));
        }
        if let (Some(base), Some(cand), Some(until), Some(live)) = (
            &args.baseline_pods,
            &args.candidate_pods,
            args.until,
            args.live,
        ) {
            if base.overlaps(cand) {
                return Err(conflict("pod UID sets must be disjoint"));
            }
            if until.unix_nanos() % 60_000_000_000 != 0 || live.as_nanos() % 60_000_000_000 != 0 {
                return Err(conflict(
                    "Aligned metrics require a whole-minute duration and UTC minute boundary",
                ));
            }
        }
        if args.until.is_some() && args.live.is_none() {
            return Err(
                Cli::command().error(ErrorKind::MissingRequiredArgument, "--until needs --live")
            );
        }
        if args.store.store != StoreKind::Imbh {
            if args.live.is_some() && !ch {
                return Err(conflict(
                    "--live needs --store imbh or an explicit ClickHouse metrics table",
                ));
            }
            if args.rate_from == RateFrom::Metrics {
                return Err(conflict("--rate-from metrics needs --store imbh"));
            }
        }
        args.sample(now)
            .map(|_| ())
            .map_err(|message| Cli::command().error(ErrorKind::InvalidValue, message))
    }

    fn store_mut(&mut self) -> Option<&mut StoreArgs> {
        match self {
            Self::Compare(args) => Some(&mut args.store),
            Self::Gate(args) => Some(&mut args.store),
            Self::Revisions(args) => Some(&mut args.store),
            Self::Doctor(args) => Some(&mut args.store),
            Self::Trace(args) => Some(&mut args.store),
            Self::Mcp(args) => Some(&mut args.store),
            #[cfg(feature = "policy")]
            Self::Policy { .. } => Default::default(),
            Self::Pipeline(_) | Self::Send(_) | Self::Schema { .. } | Self::Completions { .. } => {
                None
            }
        }
    }

    /// The `--output` of the command. `schema` and `completions` have none: they always print
    /// the JSON Schema or the script. `mcp` has none: it writes MCP messages.
    pub fn output(&self) -> Option<OutputFormat> {
        match self {
            Self::Compare(args) => Some(args.output),
            Self::Revisions(args) => Some(args.output),
            Self::Doctor(args) => Some(args.output),
            Self::Trace(args) => Some(args.output),
            Self::Send(args) => Some(args.output),
            Self::Gate(args) => Some(args.output),
            #[cfg(feature = "policy")]
            Self::Policy { .. } => Default::default(),
            Self::Pipeline(_) | Self::Schema { .. } | Self::Completions { .. } | Self::Mcp(_) => {
                None
            }
        }
    }

    fn rerun(&self, matches: &ArgMatches) -> Rerun {
        let store = || store_flags(matches);
        match self {
            Self::Compare(args) => Rerun {
                store: store(),
                namespace: Some(args.namespace.clone()),
                deployment: Some(args.deployment.clone()),
                run_id: args.run_id.clone(),
                route: match args.routes.as_slice() {
                    [route] => Some(route.clone()),
                    _ => None,
                },
            },
            Self::Gate(args) => Rerun {
                store: store(),
                namespace: Some(args.namespace.clone()),
                deployment: Some(args.deployment.clone()),
                run_id: Some(args.run_id.clone()),
                route: match args.routes.as_slice() {
                    [route] => Some(route.clone()),
                    _ => None,
                },
            },
            Self::Revisions(args) => Rerun {
                store: store(),
                namespace: Some(args.namespace.clone()),
                deployment: Some(args.deployment.clone()),
                run_id: args.run_id.clone(),
                route: args.route.clone(),
            },
            Self::Doctor(args) => Rerun {
                store: store(),
                namespace: Some(args.namespace.clone()),
                deployment: Some(args.deployment.clone()),
                run_id: args.run_id.clone(),
                route: args.route.clone(),
            },
            Self::Trace(_) => Rerun {
                store: store(),
                ..Rerun::default()
            },
            #[cfg(feature = "policy")]
            Self::Policy { .. } => Default::default(),
            Self::Pipeline(_)
            | Self::Send(_)
            | Self::Schema { .. }
            | Self::Completions { .. }
            | Self::Mcp(_) => Rerun::default(),
        }
    }
}

/// The flags of the trace store and of the attributes that it holds, as the argument ID and
/// the flag.
const STORE_FLAGS: [(&str, &str); 13] = [
    ("store", "--store"),
    ("imbh_url", "--imbh-url"),
    ("imbh_ca_file", "--imbh-ca-file"),
    ("clickhouse_url", "--clickhouse-url"),
    ("clickhouse_ca_file", "--clickhouse-ca-file"),
    ("clickhouse_database", "--clickhouse-database"),
    ("clickhouse_table", "--clickhouse-table"),
    ("tempo_url", "--tempo-url"),
    ("tempo_ca_file", "--tempo-ca-file"),
    ("tempo_window", "--tempo-window"),
    ("revision_attribute", "--revision-attribute"),
    ("run_id_attribute", "--run-id-attribute"),
    ("status_attribute", "--status-attribute"),
];

/// The store flags given on the command line, in the order of `--help`. A value from the
/// environment or a default is left out. An `--imbh-url` that can carry a user, a password,
/// or a token, with `@`, `?`, or `#`, is named without its value.
fn store_flags(matches: &ArgMatches) -> Vec<StoreFlag> {
    STORE_FLAGS
        .iter()
        .filter(|(id, _)| matches.value_source(id) == Some(ValueSource::CommandLine))
        .map(|&(id, flag)| {
            let value = matches
                .get_raw(id)
                .and_then(|mut values| values.next())
                .and_then(OsStr::to_str)
                .filter(|value| id != "imbh_url" || !value.contains(['@', '?', '#']))
                .map(str::to_owned);
            StoreFlag { flag, value }
        })
        .collect()
}

/// What finds a required value that is missing, by its flag.
const TIPS: [(&str, &str); 6] = [
    (
        "--namespace",
        "`kubectl get deployments --all-namespaces` lists each Deployment with its namespace",
    ),
    (
        "--deployment",
        "`kubectl get deployments --all-namespaces` lists each Deployment with its namespace",
    ),
    (
        "--expected-per-revision",
        "`revgate revisions` with the same --run-id and --route counts the spans of each revision, and `revgate send` counts the responses",
    ),
    (
        "--run-id",
        "a run ID names one test run: give `revgate send --run-id` a new one, then give `revgate compare` the same",
    ),
    (
        "--route",
        "the route is the SERVER span name `{method} {http.route}`, such as 'GET /checkout', and `revgate doctor --route` checks the spans of one",
    ),
    (
        "<TRACE_ID>",
        "`revgate compare` names failed traces in its evidence, and `revgate doctor` the traces of each failed check",
    ),
];

/// Adds a tip for each missing required value that names the command that finds it.
fn with_tips(mut error: clap::Error) -> clap::Error {
    if error.kind() != ErrorKind::MissingRequiredArgument {
        return error;
    }
    let Some(ContextValue::Strings(missing)) = error.get(ContextKind::InvalidArg) else {
        return error;
    };
    let mut tips: Vec<&str> = Vec::new();
    for arg in missing {
        let flag = arg.split(' ').next().unwrap_or_default();
        if let Some((_, tip)) = TIPS.iter().find(|(name, _)| *name == flag)
            && !tips.contains(tip)
        {
            tips.push(tip);
        }
    }
    if !tips.is_empty() {
        error.insert(
            ContextKind::Suggested,
            ContextValue::StyledStrs(tips.into_iter().map(StyledStr::from).collect()),
        );
    }
    error
}

impl Cli {
    /// Parses the process arguments, exiting with code 2 on any argument error.
    pub fn parse_args() -> Self {
        Self::parse_from_command(Self::command(), std::env::args_os())
            .unwrap_or_else(|error| error.exit())
    }

    fn parse_from_command(
        command: clap::Command,
        args: impl IntoIterator<Item = impl Into<OsString> + Clone>,
    ) -> Result<Self, clap::Error> {
        let matches = command.try_get_matches_from(args).map_err(with_tips)?;
        let mut cli =
            Self::from_arg_matches(&matches).map_err(|error| error.format(&mut Self::command()))?;
        if let Some((_, sub)) = matches.subcommand() {
            cli.rerun = cli.command.rerun(sub);
        }
        if let Some(store) = cli.command.store_mut()
            && store.store == StoreKind::Clickhouse
        {
            match Login::from_env() {
                Ok(login) => store.clickhouse_login = login,
                Err(message) => {
                    return Err(Self::command().error(ErrorKind::InvalidValue, message));
                }
            }
        }
        cli.command.check_metrics(now())?;
        let kubernetes = match &cli.command {
            Command::Revisions(args) => Some(&args.kubernetes),
            Command::Compare(args) => Some(&args.kubernetes),
            _ => None,
        };
        if let Some(kubernetes) = kubernetes {
            if kubernetes.cluster && !KUBERNETES {
                return Err(Self::command().error(ErrorKind::InvalidValue, NO_KUBERNETES));
            }
            if kubernetes.kube_context.is_some() && !kubernetes.cluster {
                return Err(Self::command().error(
                    ErrorKind::MissingRequiredArgument,
                    "--kube-context needs --cluster or REVGATE_CLUSTER",
                ));
            }
        }
        if matches!(cli.command, Command::Gate(_)) && !KUBERNETES {
            return Err(Self::command().error(
                ErrorKind::InvalidValue,
                "revgate gate needs the Kubernetes mode: this build of revgate has no Kubernetes support",
            ));
        }
        if let Command::Compare(args) = &cli.command {
            match (&args.baseline, &args.candidate) {
                (Some(baseline), Some(candidate)) if baseline == candidate => {
                    return Err(Self::command().error(
                        ErrorKind::ArgumentConflict,
                        "--baseline and --candidate must name different revisions",
                    ));
                }
                (Some(_), None) | (None, Some(_)) => {
                    return Err(Self::command().error(
                        ErrorKind::MissingRequiredArgument,
                        "--baseline and --candidate go together: give both, or neither with --cluster",
                    ));
                }
                (None, None) if !args.kubernetes.cluster => {
                    return Err(Self::command().error(
                        ErrorKind::MissingRequiredArgument,
                        "--baseline and --candidate are required without --cluster:\n  --baseline <BASELINE>\n  --candidate <CANDIDATE>\n\ntip: `revgate revisions --namespace <NAMESPACE> --deployment <DEPLOYMENT> --run-id <RUN_ID>` lists the revisions that served the run, oldest first",
                    ));
                }
                _ => {}
            }
        }
        Ok(cli)
    }

    /// Exits with code 2 with an argument error of `message`.
    pub fn reject(message: String) -> ! {
        Self::command()
            .error(ErrorKind::InvalidValue, message)
            .exit()
    }

    /// Exits with code 2: this build has no Kubernetes support.
    #[cfg(not(feature = "kubernetes"))]
    pub fn reject_cluster() -> ! {
        Self::command()
            .error(ErrorKind::InvalidValue, NO_KUBERNETES)
            .exit()
    }

    /// Exits with code 2: this build has no Kubernetes support. `Cli` rejects `gate` first.
    #[cfg(not(feature = "kubernetes"))]
    pub fn reject_gate() -> ! {
        Self::command()
            .error(
                ErrorKind::InvalidValue,
                "revgate gate needs the Kubernetes mode: this build of revgate has no Kubernetes support",
            )
            .exit()
    }

    /// Exits with code 2: this build has no MCP server.
    #[cfg(not(feature = "mcp"))]
    pub fn reject_mcp() -> ! {
        Self::command()
            .error(
                ErrorKind::InvalidValue,
                "revgate mcp needs the MCP server: this build of revgate has no MCP support",
            )
            .exit()
    }

    /// Parses the command line of a tool call as the process arguments are parsed, and puts
    /// the store of the server in place of the store of the call. `REVGATE_CLUSTER` is not
    /// read: the tools never use the Kubernetes mode. The error is the text that the command
    /// prints, without color.
    #[cfg(feature = "mcp")]
    pub fn parse_tool_call(argv: &[String], store: &StoreArgs) -> Result<Command, String> {
        let command = tool_command();
        let mut cli =
            Self::parse_from_command(command, argv).map_err(|error| error.render().to_string())?;
        if matches!(&cli.command,Command::Compare(args) if args.prometheus_url.is_some()) {
            return Err("Prometheus is unavailable in MCP tools".to_owned());
        }
        if let Some(own) = cli.command.store_mut() {
            *own = store.clone();
        }
        cli.command
            .check_metrics(now())
            .map_err(|error| error.render().to_string())?;
        Ok(cli.command)
    }
}

/// The command line of the tools: the Kubernetes mode is off whatever `REVGATE_CLUSTER` says,
/// so `compare` needs `--baseline` and `--candidate`.
#[cfg(feature = "mcp")]
fn tool_command() -> clap::Command {
    let off = |cluster: clap::Arg| cluster.env(None::<&'static str>);
    Cli::command()
        .mut_subcommand("revisions", |revisions| revisions.mut_arg("cluster", off))
        .mut_subcommand("compare", |compare| {
            compare
                .mut_arg("cluster", off)
                .mut_arg("baseline", |arg| arg.required(true))
                .mut_arg("candidate", |arg| arg.required(true))
        })
}

/// The arguments that the MCP server never offers in a tool, besides the store flags, which it
/// fixes when it starts: the output format, which is always JSON, the Kubernetes mode, and the
/// help.
#[cfg(feature = "mcp")]
const NOT_IN_TOOLS: [&str; 10] = [
    "clickhouse_metrics_table",
    "deadline_ms",
    "min_within_pct",
    "prometheus_url",
    "baseline_pods",
    "candidate_pods",
    "output",
    "cluster",
    "kube_context",
    "help",
];

/// The tools of the MCP server, made from the subcommands of the same name: each flag that is
/// shown in `--help` and not fixed by the server is an argument.
#[cfg(feature = "mcp")]
pub fn tools() -> Vec<mcp::Tool> {
    let command = tool_command();
    let store = StoreArgs::augment_args(clap::Command::new("store"));
    let owned: Vec<&str> = store
        .get_arguments()
        .map(|arg| arg.get_id().as_str())
        .chain(NOT_IN_TOOLS)
        .collect();
    mcp::ToolName::ALL
        .into_iter()
        .filter_map(|name| {
            let sub = command.find_subcommand(name.as_str())?;
            let params = sub
                .get_arguments()
                .filter(|arg| !arg.is_hide_set() && !owned.contains(&arg.get_id().as_str()))
                .filter_map(tool_param)
                .collect();
            Some(mcp::Tool {
                name,
                about: sub.get_about().map(ToString::to_string).unwrap_or_default(),
                params,
            })
        })
        .collect()
}

#[cfg(feature = "mcp")]
fn tool_param(arg: &clap::Arg) -> Option<mcp::Param> {
    let kind = match arg.get_action() {
        ArgAction::SetTrue => mcp::Kind::Boolean,
        ArgAction::Append => mcp::Kind::List,
        ArgAction::Set
            if arg.get_value_parser().type_id() == std::any::TypeId::of::<NonZeroU64>() =>
        {
            mcp::Kind::Count
        }
        ArgAction::Set => mcp::Kind::Text,
        _ => return None,
    };
    let flag = arg.get_long().map(str::to_owned);
    Some(mcp::Param {
        name: flag
            .as_deref()
            .unwrap_or(arg.get_id().as_str())
            .replace('-', "_"),
        flag,
        kind,
        required: arg.is_required_set(),
        description: arg
            .get_long_help()
            .or(arg.get_help())
            .map(ToString::to_string)
            .unwrap_or_default(),
        default: arg
            .get_default_values()
            .first()
            .map(|value| value.to_string_lossy().into_owned()),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn a_live_window_of_exactly_one_second_is_the_shortest_accepted() {
        assert_eq!(parse_live("1s"), Ok(Duration::from_secs(1)));
        assert_eq!(
            parse_live("999ms"),
            Err("duration must be at least 1s".to_owned())
        );
    }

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

    #[test]
    fn auto_is_text_on_a_terminal_and_color_needs_a_terminal_that_allows_it() {
        let text = |color| Rendering::Text { color };
        for (format, terminal, allowed, want) in [
            (OutputFormat::Auto, true, true, text(true)),
            (OutputFormat::Auto, true, false, text(false)),
            (OutputFormat::Auto, false, true, Rendering::Json),
            (OutputFormat::Text, true, true, text(true)),
            (OutputFormat::Text, true, false, text(false)),
            (OutputFormat::Text, false, true, text(false)),
            (OutputFormat::Json, true, true, Rendering::Json),
            (OutputFormat::Json, false, false, Rendering::Json),
            (OutputFormat::Markdown, true, true, Rendering::Markdown),
            (OutputFormat::Markdown, false, false, Rendering::Markdown),
        ] {
            assert_eq!(
                format.rendering(terminal, allowed),
                want,
                "{format:?} {terminal} {allowed}"
            );
        }
    }

    #[test]
    fn pipeline_is_json_only_and_preserves_existing_cli_rendering() {
        let pipeline = Cli::try_parse_from(["revgate", "pipeline", "--plan", "plan.json"]).unwrap();
        assert!(pipeline.command.output().is_none());
        let trace = [
            "revgate",
            "trace",
            "4bf92f3577b34da6a3ce929d0e0e4736",
            "--store",
            "clickhouse",
            "--output",
            "json",
        ];
        assert!(matches!(
            Cli::try_parse_from(trace).unwrap().command.output(),
            Some(OutputFormat::Json)
        ));
        assert_ne!(rerun_of(&trace), Rerun::default());
    }

    fn rerun_of(args: &[&str]) -> Rerun {
        let matches = Cli::command().try_get_matches_from(args).unwrap();
        let (_, sub) = matches.subcommand().unwrap();
        Cli::from_arg_matches(&matches).unwrap().command.rerun(sub)
    }

    fn flag(flag: &'static str, value: Option<&str>) -> StoreFlag {
        StoreFlag {
            flag,
            value: value.map(str::to_owned),
        }
    }

    #[test]
    fn the_next_command_repeats_only_the_store_flags_given_on_the_command_line() {
        let trace = "4bf92f3577b34da6a3ce929d0e0e4736";
        assert_eq!(rerun_of(&["revgate", "trace", trace]), Rerun::default());
        assert_eq!(
            rerun_of(&[
                "revgate",
                "trace",
                trace,
                "--clickhouse-table",
                "spans",
                "--store",
                "clickhouse",
                "--clickhouse-url",
                "http://ch:8123",
                "--clickhouse-database",
                "otel",
            ])
            .store,
            [
                flag("--store", Some("clickhouse")),
                flag("--clickhouse-url", Some("http://ch:8123")),
                flag("--clickhouse-database", Some("otel")),
                flag("--clickhouse-table", Some("spans")),
            ]
        );
    }

    #[test]
    fn an_imbh_url_that_can_carry_a_secret_is_named_without_its_value() {
        for url in [
            "http://u:p@imbh:4318",
            "http://imbh:4318/?token=t",
            "http://imbh:4318/#t",
        ] {
            assert_eq!(
                rerun_of(&[
                    "revgate",
                    "trace",
                    "4bf92f3577b34da6a3ce929d0e0e4736",
                    "--imbh-url",
                    url
                ])
                .store,
                [flag("--imbh-url", None)],
                "{url}"
            );
        }
        assert_eq!(
            rerun_of(&[
                "revgate",
                "trace",
                "4bf92f3577b34da6a3ce929d0e0e4736",
                "--imbh-url",
                "http://imbh:4318"
            ])
            .store,
            [flag("--imbh-url", Some("http://imbh:4318"))]
        );
    }

    #[test]
    fn an_update_of_compare_replaces_its_routes_and_checks_them_again() {
        let compare = |routes: &[&str]| -> Vec<String> {
            [
                "revgate",
                "compare",
                "--namespace",
                "demo",
                "--deployment",
                "checkout",
                "--run-id",
                "smoke-42",
                "--baseline",
                "64b8d95f77",
                "--candidate",
                "75bc9649b6",
                "--expected-per-revision",
                "100",
            ]
            .into_iter()
            .chain(routes.iter().flat_map(|route| ["--route", route]))
            .map(str::to_owned)
            .collect()
        };
        let routes = |cli: &Cli| -> Vec<String> {
            match &cli.command {
                Command::Compare(args) => args
                    .routes
                    .as_slice()
                    .iter()
                    .map(|route| route.as_str().to_owned())
                    .collect(),
                _ => Vec::new(),
            }
        };
        let mut cli = Cli::try_parse_from(compare(&["GET /a"])).unwrap();
        cli.try_update_from(compare(&["GET /b", "POST /c"]))
            .unwrap();
        assert_eq!(routes(&cli), ["GET /b", "POST /c"]);
        let error = cli
            .try_update_from(compare(&["GET /b", "GET /b"]))
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("--route 'GET /b' is given twice"),
            "{error}"
        );
        for command in [
            Routes::augment_args(clap::Command::new("t")),
            Routes::augment_args_for_update(clap::Command::new("t")),
        ] {
            let matches = command
                .try_get_matches_from(["t", "--route", "GET /a", "--route", "GET /b"])
                .unwrap();
            assert_eq!(
                Routes::from_arg_matches(&matches).unwrap(),
                Routes::new(vec!["GET /a".parse().unwrap(), "GET /b".parse().unwrap()]).unwrap()
            );
        }
    }

    #[test]
    fn each_command_carries_its_filters_into_the_next_command() {
        let filters = [
            "--namespace",
            "demo",
            "--deployment",
            "checkout",
            "--run-id",
            "smoke-42",
            "--route",
            "GET /checkout",
        ];
        let want = Rerun {
            store: Vec::new(),
            namespace: Some("demo".parse().unwrap()),
            deployment: Some("checkout".parse().unwrap()),
            run_id: Some("smoke-42".parse().unwrap()),
            route: Some("GET /checkout".parse().unwrap()),
        };
        for command in ["revisions", "doctor"] {
            let args: Vec<&str> = ["revgate", command].into_iter().chain(filters).collect();
            assert_eq!(rerun_of(&args), want, "{command}");
        }
        let compare: Vec<&str> = ["revgate", "compare"]
            .into_iter()
            .chain(filters)
            .chain([
                "--baseline",
                "64b8d95f77",
                "--candidate",
                "75bc9649b6",
                "--expected-per-revision",
                "100",
            ])
            .collect();
        assert_eq!(rerun_of(&compare), want);
        let several: Vec<&str> = compare
            .iter()
            .copied()
            .chain(["--route", "POST /cart"])
            .collect();
        assert_eq!(
            rerun_of(&several),
            Rerun {
                route: None,
                ..want.clone()
            }
        );
        let gate: Vec<&str> = ["revgate", "gate"]
            .into_iter()
            .chain(filters)
            .chain(["--url", "http://app/", "--count", "1"])
            .chain(["--expected-per-revision", "100"])
            .collect();
        assert_eq!(rerun_of(&gate), want);
        let several_gate: Vec<&str> = gate
            .iter()
            .copied()
            .chain(["--route", "POST /cart"])
            .collect();
        assert_eq!(
            rerun_of(&several_gate),
            Rerun {
                route: None,
                ..want.clone()
            }
        );
        assert_eq!(
            rerun_of(&[
                "revgate",
                "send",
                "--url",
                "http://app/",
                "--run-id",
                "r",
                "--count",
                "1"
            ]),
            Rerun::default()
        );
    }

    fn tips(args: &[&str]) -> String {
        with_tips(Cli::command().try_get_matches_from(args).unwrap_err()).to_string()
    }

    #[test]
    fn a_missing_value_names_the_command_that_finds_it_once() {
        let text = tips(&[
            "revgate",
            "compare",
            "--namespace",
            "demo",
            "--deployment",
            "checkout",
        ]);
        for tip in TIPS.iter().take(5).skip(2).map(|(_, tip)| tip) {
            assert_eq!(text.matches(tip).count(), 1, "{tip}: {text}");
        }
        assert!(!text.contains(TIPS[0].1), "{text}");
        let text = tips(&["revgate", "trace"]);
        assert!(text.contains(&format!("tip: {}", TIPS[5].1)), "{text}");
        assert_eq!(text.matches("tip:").count(), 1, "{text}");
    }

    #[test]
    fn another_error_gets_no_tip() {
        let text = tips(&["revgate", "compare", "--output", "yaml"]);
        assert!(!text.contains("tip:"), "{text}");
        let text = tips(&["revgate", "revisions"]);
        assert!(text.contains(TIPS[0].1), "{text}");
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

#[derive(Debug, Args)]
pub struct PipelineArgs {
    /// Trusted v2 plan with a closed UTC window and producer counts.
    #[arg(long)]
    pub plan: std::path::PathBuf,
    /// Read a finite NDJSON file instead of stdin.
    #[arg(long, conflicts_with = "log_dir")]
    pub input: Option<std::path::PathBuf>,
    /// Poll <source>.ndjson files on a read-only mount.
    #[arg(long)]
    pub log_dir: Option<std::path::PathBuf>,
    /// Milliseconds between log snapshots.
    #[arg(long,default_value_t=1000,value_parser=clap::value_parser!(u64).range(10..=60000),requires="log_dir")]
    pub poll_ms: u64,
    /// Total input and evaluation timeout in milliseconds.
    #[arg(long,default_value_t=30000,value_parser=clap::value_parser!(u64).range(1..=300000))]
    pub timeout_ms: u64,
    /// Publish complete baseline records to a new snapshot without issuing a verdict.
    #[arg(long, conflicts_with = "baseline_file")]
    pub capture: Option<std::path::PathBuf>,
    /// Read the exact prior window pinned in the plan and compare candidate input.
    #[arg(long)]
    pub baseline_file: Option<std::path::PathBuf>,
}
