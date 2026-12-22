use std::env;
use std::io::{self, IsTerminal, Write};
#[cfg(feature = "mcp")]
use std::io::{BufRead, Read};
use std::process::ExitCode;
use std::time::Instant;

use revgate::aligned::{self, Source};
#[cfg(feature = "kubernetes")]
use revgate::cli::GateArgs;
use revgate::cli::{self, RateFrom, Sample, StoreArgs, StoreKind};
use revgate::cli::{
    Cli, Command, CompareArgs, DoctorArgs, Rendering, RevisionsArgs, SchemaName, SendArgs,
    TraceArgs,
};
use revgate::clickhouse;
#[cfg(feature = "kubernetes")]
use revgate::cluster;
use revgate::diagnosis::{Check, Diagnosis};
use revgate::domain::{ClusterSides, Revision, RevisionSummary};
#[cfg(feature = "kubernetes")]
use revgate::domain::{ClusterView, GateAction, GateRun};
use revgate::imbh;
#[cfg(feature = "mcp")]
use revgate::mcp;
use revgate::report::RateSource;
use revgate::report::text::Rerun;
use revgate::report::{
    self, COMPARE_SCHEMA, DOCTOR_SCHEMA, EXIT_INTERNAL, REVISIONS_SCHEMA, Report, SEND_SCHEMA,
    TRACE_SCHEMA,
};
use revgate::send::SendTally;
use revgate::store::{self, LiveQuery, TraceStore};
use revgate::target;
use revgate::tempo;
use revgate::trace::TraceView;
#[cfg(feature = "kubernetes")]
use revgate::verdict::judge_routes;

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
        StoreKind::Tempo => Box::new(tempo::Client::new(
            &args.tempo_url,
            args.tempo_ca_file.as_ref(),
            args.attributes(),
            args.tempo_window,
        )),
    }
}

fn compare(args: &CompareArgs) -> Report {
    let deadline = Instant::now() + args.timeout;
    let judged = compare_before(args, deadline);
    on_time(deadline, judged)
}

fn on_time(deadline: Instant, judged: Report) -> Report {
    if judged.status != report::Status::Pass {
        return judged;
    }
    match store::budget(deadline, Instant::now()) {
        Ok(_) => judged,
        Err(error) => report::query_failed(&error.to_string()),
    }
}

fn compare_before(args: &CompareArgs, deadline: Instant) -> Report {
    let sample = match args.sample(cli::now()) {
        Ok(sample) => sample,
        Err(message) => Cli::reject(message),
    };
    let (baseline, candidate, cluster) = match sides(args) {
        Ok(sides) => sides,
        Err(error) => {
            eprintln!("revgate: {error}");
            return report::cluster_failed(&error);
        }
    };
    let timeout = match store::budget(deadline, Instant::now()) {
        Ok(timeout) => timeout,
        Err(error) => return report::query_failed(&error.to_string()),
    };
    let Collected {
        observations,
        window,
        coverage,
        histograms,
        incomplete_probes,
        unsettled,
    } = match collect_sample(args, sample, baseline, candidate, timeout) {
        Ok(result) => result,
        Err(error) => {
            eprintln!("revgate: {error}");
            return report::query_failed(&error);
        }
    };
    let judged = report::compare_samples(
        observations,
        args.expected_per_revision,
        args.max_delta_pp,
        args.max_p95_increase_pct,
        revgate::verdict::Policy {
            incomplete_probes,
            strict: args.strict,
            ceiling: args.ceiling,
            both: args.ceiling_scope.as_deref() == Some("both"),
        },
        args.percentiles(),
        histograms,
    )
    .with_unsettled(&unsettled)
    .with_cluster(cluster);
    if let (Some(window), Some((rate, coverage))) = (window, coverage) {
        return judged.aligned(rate, coverage).live(window);
    }
    match (window, args.rate_from) {
        (Some(window), _) => judged.counted_by_metrics().live(window),
        (None, RateFrom::Spans) => judged,
        (None, RateFrom::Metrics) => judged.counted_by_metrics(),
    }
}

struct Collected {
    observations: Vec<revgate::domain::RouteObservation>,
    window: Option<revgate::domain::LiveWindow>,
    coverage: Option<(RateSource, Vec<revgate::domain::Coverage>)>,
    histograms: Option<Vec<revgate::domain::HistogramPair>>,
    incomplete_probes: bool,
    unsettled: Vec<revgate::domain::Route>,
}

fn collect_sample(
    args: &CompareArgs,
    sample: Sample,
    baseline: Revision,
    candidate: Revision,
    timeout: std::time::Duration,
) -> Result<Collected, String> {
    let mut coverage = None;
    let mut histograms = None;

    let metrics = || {
        imbh::Client::new(
            &args.store.imbh_url,
            args.store.imbh_ca_file.as_ref(),
            args.store.attributes(),
        )
    };
    let mut incomplete_probes = false;
    let mut unsettled = Vec::new();
    let mut record = |counts: &Vec<revgate::domain::CountedRequests>| {
        unsettled = args
            .routes
            .as_slice()
            .iter()
            .filter(|route| counts.iter().any(|c| !c.settled && &c.route == *route))
            .cloned()
            .collect();
    };
    let (polled, window) = match sample {
        Sample::Run(run_id) => {
            let client = open(&args.store);
            let query = args.span_query(run_id, baseline, candidate);
            let polled = match (args.rate_from, args.probe_file.as_deref()) {
                (RateFrom::Spans, Some(path)) => {
                    let probes = target::load_probes(path, &query.run_id)?;
                    store::poll_probes(
                        client.as_ref(),
                        &query,
                        Some(&probes),
                        args.expected_per_revision,
                        timeout,
                        args.poll_interval,
                    )
                    .map(|(rows, complete)| {
                        incomplete_probes = !complete;
                        rows
                    })
                }
                (RateFrom::Spans, None) => store::poll(
                    client.as_ref(),
                    &query,
                    args.expected_per_revision,
                    timeout,
                    args.poll_interval,
                ),
                (RateFrom::Metrics, _) => {
                    let metrics = metrics();
                    store::poll_counted(
                        client.as_ref(),
                        |query, timeout| {
                            metrics.request_counts(query, timeout).inspect(&mut record)
                        },
                        &query,
                        args.expected_per_revision,
                        timeout,
                        args.poll_interval,
                    )
                }
            };
            (polled, None)
        }
        Sample::Live(window) => {
            let query = LiveQuery {
                namespace: args.namespace.clone(),
                deployment: args.deployment.clone(),
                routes: args.routes.clone(),
                baseline,
                candidate,
                window,
            };
            let polled =
                if let (Some(base), Some(cand)) = (&args.baseline_pods, &args.candidate_pods) {
                    let aligned = read_aligned(args, base, cand, &query, timeout)?;
                    coverage = Some((aligned.rate, aligned.readout.coverage));
                    histograms = aligned.histograms;
                    Ok(aligned.readout.observations)
                } else {
                    let metrics = metrics();
                    store::poll_live(
                        |query, timeout| metrics.live_spans(query, timeout),
                        |query, timeout| metrics.live_counts(query, timeout).inspect(&mut record),
                        &query,
                        args.expected_per_revision,
                        timeout,
                        args.poll_interval,
                    )
                };
            (polled, Some(window))
        }
    };
    Ok(Collected {
        observations: polled.map_err(|e| e.to_string())?,
        window,
        coverage,
        histograms,
        incomplete_probes,
        unsettled,
    })
}

struct AlignedSample {
    rate: RateSource,
    readout: aligned::Readout,
    histograms: Option<Vec<revgate::domain::HistogramPair>>,
}

fn read_aligned(
    args: &CompareArgs,
    base: &aligned::Pods,
    cand: &aligned::Pods,
    query: &LiveQuery,
    timeout: std::time::Duration,
) -> Result<AlignedSample, String> {
    let client;
    let (source, rate) = if let Some(table) = &args.clickhouse_metrics_table {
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
        (Source::Clickhouse(&client), RateSource::Clickhouse)
    } else if let Some(endpoint) = &args.prometheus_url {
        (Source::Prometheus(endpoint), RateSource::Prometheus)
    } else {
        return Err("missing metrics source".into());
    };
    let mut histograms = args.percentiles().map(|_| Vec::new());
    let result = aligned::read_snapshot(
        source,
        base,
        cand,
        query,
        timeout,
        args.deadline_ms.zip(args.min_within_pct),
        histograms.as_mut(),
    )
    .map_err(|e| e.to_string())?;
    Ok(AlignedSample {
        rate,
        readout: result,
        histograms,
    })
}

/// The revisions that `compare` judges, and their ReplicaSets in the Kubernetes mode, which
/// reads the cluster before the store is asked.
fn sides(args: &CompareArgs) -> Result<(Revision, Revision, Option<ClusterSides>), String> {
    match args.given() {
        Some((baseline, candidate)) if !args.kubernetes.cluster => Ok((baseline, candidate, None)),
        given => cluster_sides(args, given),
    }
}

#[cfg(feature = "kubernetes")]
fn cluster_sides(
    args: &CompareArgs,
    given: Option<(Revision, Revision)>,
) -> Result<(Revision, Revision, Option<ClusterSides>), String> {
    let rollout = cluster::read_rollout(
        cluster::Target {
            context: args.kubernetes.kube_context.as_deref(),
            namespace: &args.namespace,
            deployment: &args.deployment,
        },
        args.timeout - store::closing_reserve(args.timeout),
    )?;
    let ((baseline, candidate), chose) = match given {
        Some(pair) => (pair, false),
        None => {
            let (baseline, candidate) = rollout
                .in_progress()
                .map_err(|reason| reason.message(&args.deployment))?;
            eprintln!(
                "revgate: the rollout of Deployment {} is at revision {}: baseline {}, candidate {}",
                args.deployment,
                candidate.replica_set.revision,
                baseline.revision,
                candidate.revision
            );
            (
                (baseline.revision.clone(), candidate.revision.clone()),
                true,
            )
        }
    };
    let sides = rollout.sides(&baseline, &candidate, chose);
    Ok((baseline, candidate, Some(sides)))
}

/// Without the `kubernetes` feature `Cli` rejects `--cluster`, so both revisions are given and
/// `sides` never comes here.
#[cfg(not(feature = "kubernetes"))]
fn cluster_sides(_: &CompareArgs, _: Option<(Revision, Revision)>) -> ! {
    Cli::reject_cluster()
}

/// Judges the rollout in progress with test requests and `compare`, then resumes it on
/// `pass`, undoes it on `regression`, and leaves it as it is on any other result. The requests
/// stop at half of `--timeout`, polling at nine tenths, and the write uses the rest.
#[cfg(feature = "kubernetes")]
fn gate(args: &GateArgs) -> Report {
    let started = Instant::now();
    let left = |share: u32| (args.timeout * share / 10).saturating_sub(started.elapsed());
    let target = cluster::Target {
        context: args.kube_context.as_deref(),
        namespace: &args.namespace,
        deployment: &args.deployment,
    };
    let chosen = cluster::read_rollout(target, left(5)).and_then(|rollout| {
        let (baseline, candidate) = rollout
            .in_progress()
            .map_err(|reason| reason.message(&args.deployment))?;
        Ok((
            baseline.clone(),
            candidate.clone(),
            rollout.generation,
            rollout.sides(&baseline.revision, &candidate.revision, true),
        ))
    });
    let (baseline, candidate, generation, sides) = match chosen {
        Ok(chosen) => chosen,
        Err(error) => {
            eprintln!("revgate: {error}");
            return report::cluster_failed(&error);
        }
    };
    eprintln!(
        "revgate: the rollout of Deployment {} is at revision {}: baseline {}, candidate {}",
        args.deployment, candidate.replica_set.revision, baseline.revision, candidate.revision
    );
    let replies = target::send(&args.plan(), left(5));
    let tally = SendTally::of(args.count, &replies);
    let probes = revgate::send::Probes::from_answers(args.count, &replies);
    eprintln!(
        "revgate: sent {} of {} requests, {} answered",
        tally.sent, tally.requested, tally.answered
    );
    let client = open(&args.store);
    let query = args.span_query(baseline.revision.clone(), candidate.revision.clone());
    let judged = match store::poll_probes(
        client.as_ref(),
        &query,
        probes.as_ref(),
        args.expected_per_revision,
        left(9),
        args.poll_interval,
    ) {
        Ok((observations, complete)) => report::compare_with_policy(
            &judge_routes(
                observations,
                args.expected_per_revision,
                args.max_delta_pp,
                args.max_p95_increase_pct,
            ),
            args.expected_per_revision,
            args.max_delta_pp,
            args.max_p95_increase_pct,
            revgate::verdict::Policy {
                strict: args.strict,
                incomplete_probes: !complete,
                ..Default::default()
            },
        )
        .with_cluster(Some(sides)),
        Err(error) => {
            eprintln!("revgate: {error}");
            return report::query_failed(&error.to_string());
        }
    };
    let deadline = started + args.timeout;
    if let Err(error) = store::budget(deadline, Instant::now()) {
        return report::query_failed(&error.to_string());
    }
    let result = apply_gate(
        args,
        target,
        generation,
        (&baseline, &candidate),
        judged,
        tally,
        deadline
            .checked_sub(store::closing_reserve(args.timeout))
            .unwrap_or(started),
    );
    on_time(deadline, result)
}

#[cfg(feature = "kubernetes")]
fn apply_gate(
    args: &GateArgs,
    target: cluster::Target<'_>,
    generation: Option<i64>,
    (baseline, candidate): (
        &revgate::domain::ClusterRevision,
        &revgate::domain::ClusterRevision,
    ),
    judged: Report,
    tally: SendTally,
    deadline: Instant,
) -> Report {
    let action = judged.gate_action();
    let mut run = GateRun {
        action,
        dry_run: args.dry_run,
        applied: false,
        requested: tally.requested,
        sent: tally.sent,
        answered: tally.answered,
    };
    let deployment = &args.deployment;
    let (change, verdict, verb, done, rollout) = match action {
        GateAction::Nothing => {
            eprintln!("revgate: left the rollout of Deployment {deployment} as it is");
            return judged.with_gate(run);
        }
        GateAction::Resume => (
            cluster::Change::Resume,
            "pass",
            "resume",
            "resumed",
            format!(
                "the rollout of Deployment {deployment} at revision {} ({})",
                candidate.replica_set.revision, candidate.revision
            ),
        ),
        GateAction::Undo => (
            cluster::Change::Undo(&baseline.revision),
            "regression",
            "undo",
            "undid",
            format!(
                "the rollout of Deployment {deployment} to revision {} ({})",
                baseline.replica_set.revision, baseline.revision
            ),
        ),
    };
    if args.dry_run {
        eprintln!("revgate: dry run: would {verb} {rollout}");
        return judged.with_gate(run);
    }
    match cluster::write_change(target, generation, change, deadline) {
        Ok(()) => {
            run.applied = true;
            eprintln!("revgate: {done} {rollout}");
            judged.with_gate(run)
        }
        Err(error) => {
            let error = format!(
                "the verdict is {verdict}, but revgate did not {verb} the rollout: {error}"
            );
            eprintln!("revgate: {error}");
            report::cluster_failed(&error)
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
            if args.kubernetes.cluster {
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
    match cluster::read_rollout(
        cluster::Target {
            context: args.kubernetes.kube_context.as_deref(),
            namespace: &args.namespace,
            deployment: &args.deployment,
        },
        deadline.saturating_duration_since(Instant::now()),
    ) {
        Ok(rollout) => {
            let replica_sets = rollout.replica_sets;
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
    let receipts = match args
        .probe_file
        .as_ref()
        .map(std::fs::File::create_new)
        .transpose()
    {
        Ok(file) => file,
        Err(error) => Cli::reject(error.to_string()),
    };
    let outcomes = target::send(&args.plan(), args.timeout);
    let tally = SendTally::of(args.count, &outcomes);
    if let Some(file) = receipts
        && let Err(error) = target::save_probes(file, &args.run_id, args.count, &outcomes)
    {
        Cli::reject(error);
    }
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
        #[cfg(feature = "policy")]
        Command::Policy { evaluate, yaml } => {
            let (v, code) = revgate::input::policy(evaluate, yaml);
            (serde_json::to_string(&v), code)
        }
        Command::Schema { command } => {
            let schema = match command {
                #[cfg(feature = "policy")]
                SchemaName::Policy => include_str!("../schema/policy.v1.json"),
                SchemaName::Pipeline => include_str!("../schema/pipeline.v2.json"),
                SchemaName::Compare => COMPARE_SCHEMA,
                SchemaName::Revisions => REVISIONS_SCHEMA,
                SchemaName::Doctor => DOCTOR_SCHEMA,
                SchemaName::Trace => TRACE_SCHEMA,
                SchemaName::Send => SEND_SCHEMA,
            };
            (Ok(schema.trim_end().to_owned()), 0)
        }
        Command::Completions { shell } => (Ok(shell.script().trim_end().to_owned()), 0),
        Command::Pipeline(args) => {
            let (text, code) = revgate::input::pipeline(args);
            (Ok(text), code)
        }
        Command::Compare(args) => encode(compare(&args), rendering, &cli.rerun),
        Command::Revisions(args) => encode(revisions(&args), rendering, &cli.rerun),
        Command::Doctor(args) => encode(doctor(&args), rendering, &cli.rerun),
        Command::Trace(args) => encode(trace(&args), rendering, &cli.rerun),
        Command::Send(args) => encode(send(&args), rendering, &cli.rerun),
        #[cfg(feature = "kubernetes")]
        Command::Gate(args) => encode(gate(&args), rendering, &cli.rerun),
        #[cfg(not(feature = "kubernetes"))]
        Command::Gate(_) => Cli::reject_gate(),
        #[cfg(feature = "mcp")]
        Command::Mcp(args) => return serve(&args),
        #[cfg(not(feature = "mcp"))]
        Command::Mcp(_) => Cli::reject_mcp(),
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
        Some(Rendering::Markdown) => Ok(report::text::markdown(&report, rerun)),
        Some(Rendering::Json) | None => report.json(),
    };
    (text, report.status.exit_code())
}

/// One line of stdin.
#[cfg(feature = "mcp")]
#[derive(Debug, PartialEq, Eq)]
enum Line {
    /// A line, without its newline.
    Message(Vec<u8>),
    /// A line longer than the limit, read to its newline and dropped.
    Oversized,
    /// The end of stdin.
    End,
}

/// Reads one line of at most `limit` bytes before its newline, without holding more than
/// `limit` + 1 bytes of a longer line.
#[cfg(feature = "mcp")]
fn read_line(input: &mut impl BufRead, limit: usize) -> io::Result<Line> {
    let mut line = Vec::new();
    let bound = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    Read::take(&mut *input, bound).read_until(b'\n', &mut line)?;
    if line.last() == Some(&b'\n') {
        line.pop();
        return Ok(Line::Message(line));
    }
    if line.len() <= limit {
        return Ok(if line.is_empty() {
            Line::End
        } else {
            Line::Message(line)
        });
    }
    input.skip_until(b'\n')?;
    Ok(Line::Oversized)
}

/// Runs the command line of a tool call against the store of the server.
#[cfg(feature = "mcp")]
fn run_tool(argv: &[String], store: &StoreArgs) -> Result<Report, String> {
    match Cli::parse_tool_call(argv, store)? {
        Command::Compare(args) if args.probe_file.is_some() => {
            Err("probe files require the CLI".into())
        }
        Command::Compare(args) => Ok(compare(&args)),
        Command::Revisions(args) => Ok(revisions(&args)),
        Command::Doctor(args) => Ok(doctor(&args)),
        Command::Trace(args) => Ok(trace(&args)),
        #[cfg(feature = "policy")]
        Command::Policy { .. } => Err("use the offline policy tool".to_owned()),
        Command::Pipeline(_)
        | Command::Send(_)
        | Command::Gate(_)
        | Command::Schema { .. }
        | Command::Completions { .. }
        | Command::Mcp(_) => Err("this command is not a tool".to_owned()),
    }
}

/// Serves MCP over stdio until stdin ends: one JSON-RPC message per line in, one per line out.
/// Progress goes to stderr, as it does for the commands.
#[cfg(feature = "mcp")]
fn serve(args: &cli::McpArgs) -> ExitCode {
    let store = &args.store;
    let mut server = mcp::Server::new(revgate::cli::tools());
    let mut input = io::stdin().lock();
    loop {
        let reply = match read_line(&mut input, mcp::MAX_MESSAGE_BYTES) {
            Ok(Line::End) => return ExitCode::SUCCESS,
            Ok(Line::Oversized) => mcp::oversized(),
            Ok(Line::Message(line)) => {
                #[cfg(feature = "policy")]
                if args.policy_tool {
                    server.enable_policy(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |v| v.as_secs()),
                    );
                }
                match server.receive(&line) {
                    mcp::Step::Quiet => continue,
                    mcp::Step::Reply(reply) => reply,
                    mcp::Step::Call(call) => {
                        let outcome = run_tool(&call.argv, store);
                        mcp::answer(&call, outcome.as_ref().map_err(String::as_str))
                    }
                }
            }
            Err(error) => {
                eprintln!("revgate: cannot read stdin: {error}");
                return ExitCode::from(EXIT_INTERNAL);
            }
        };
        if let Err(error) = write_stdout(&reply) {
            eprintln!("revgate: cannot write to stdout: {error}");
            return ExitCode::from(EXIT_INTERNAL);
        }
    }
}

#[cfg(all(test, feature = "mcp"))]
#[allow(clippy::unwrap_used)]
mod read_line_tests {
    use std::io::Cursor;

    use super::{Line, read_line};

    fn lines(input: &str, limit: usize, count: usize) -> Vec<Line> {
        let mut input = Cursor::new(input.as_bytes().to_vec());
        (0..count)
            .map(|_| read_line(&mut input, limit).unwrap())
            .collect()
    }

    fn message(text: &str) -> Line {
        Line::Message(text.as_bytes().to_vec())
    }

    #[test]
    fn lines_up_to_the_limit_are_messages_without_their_newline() {
        assert_eq!(
            lines("abc\n\nde\nfgh", 3, 6),
            [
                message("abc"),
                message(""),
                message("de"),
                message("fgh"),
                Line::End,
                Line::End
            ]
        );
    }

    #[test]
    fn empty_input_is_the_end() {
        assert_eq!(lines("", 3, 2), [Line::End, Line::End]);
    }

    #[test]
    fn a_longer_line_is_skipped_to_its_newline() {
        assert_eq!(
            lines("abcd\nxy\nabcdefgh", 3, 5),
            [
                Line::Oversized,
                message("xy"),
                Line::Oversized,
                Line::End,
                Line::End
            ]
        );
    }
}

#[test]
fn a_finished_evaluation_cannot_return_a_pass_at_expiry() {
    let failure = report::cluster_failed("fixture");
    assert_eq!(
        on_time(Instant::now(), failure).status,
        report::Status::ClusterFailed
    );
    let mut result = report::query_failed("fixture");
    result.status = report::Status::Pass;
    assert_eq!(
        on_time(Instant::now(), result).status,
        report::Status::QueryFailed
    );
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_rejects_local_probe_files_before_reading() {
    use clap::Parser;
    let argv = [
        "revgate",
        "compare",
        "--namespace",
        "demo",
        "--deployment",
        "checkout",
        "--run-id",
        "test",
        "--route",
        "GET /checkout",
        "--baseline",
        "blue",
        "--candidate",
        "green",
        "--expected-per-revision",
        "1",
        "--probe-file",
        "unavailable.json",
    ]
    .map(String::from);
    let cli = Cli::parse_from(&argv);
    let Command::Compare(args) = cli.command else {
        unreachable!()
    };
    assert!(
        matches!(run_tool(&argv, &args.store),Err(error) if error == "probe files require the CLI")
    );
}
