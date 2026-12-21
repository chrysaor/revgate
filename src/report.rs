//! Turns a verdict, a list of revisions, a diagnosis, the spans of a trace, the tally of a
//! `send` run, or a query failure into the stdout JSON object and the exit code.

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use serde::Serialize;

use crate::diagnosis::{Check, Diagnosis};
use crate::domain::{
    AttributeNames, ClusterSides, ClusterView, GateAction, GateRun, LiveWindow, MaxDeltaPp,
    MaxP95IncreasePct, ReplicaSetState, RevisionSummary, RevisionTally, RunId,
};
use crate::send::SendTally;
use crate::trace::{SpanKind, SpanStatus, TraceView};
use crate::verdict::{
    Check as VerdictCheck, Evidence, InconclusiveReason, Kind, Latency, P95s, Resolution,
    RouteVerdict, Verdict, Warning, worst,
};

pub mod text;

pub const SCHEMA_VERSION: u32 = 1;
/// The exit code when revgate cannot encode or write its report.
pub const EXIT_INTERNAL: u8 = 5;
pub const COMPARE_SCHEMA: &str = include_str!("../schema/compare.v1.json");
pub const REVISIONS_SCHEMA: &str = include_str!("../schema/revisions.v1.json");
pub const DOCTOR_SCHEMA: &str = include_str!("../schema/doctor.v1.json");
pub const TRACE_SCHEMA: &str = include_str!("../schema/trace.v1.json");
pub const SEND_SCHEMA: &str = include_str!("../schema/send.v1.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    Pass,
    Regression,
    Inconclusive,
    QueryFailed,
    ChecksFailed,
    NotFound,
    ClusterFailed,
    Incomplete,
}

impl Status {
    /// The statuses that `compare` reports.
    pub const COMPARE: [Status; 5] = [
        Status::Pass,
        Status::Regression,
        Status::Inconclusive,
        Status::QueryFailed,
        Status::ClusterFailed,
    ];
    /// The statuses that `revisions` reports.
    pub const REVISIONS: [Status; 3] = [Status::Ok, Status::QueryFailed, Status::ClusterFailed];
    /// The statuses that `doctor` reports.
    pub const DOCTOR: [Status; 3] = [Status::Ok, Status::ChecksFailed, Status::QueryFailed];
    /// The statuses that `trace` reports.
    pub const TRACE: [Status; 3] = [Status::Ok, Status::NotFound, Status::QueryFailed];
    /// The statuses that `send` reports.
    pub const SEND: [Status; 2] = [Status::Ok, Status::Incomplete];

    pub fn exit_code(self) -> u8 {
        match self {
            Status::Ok => 0,
            Status::Pass => 0,
            Status::Regression => 1,
            Status::Inconclusive => 3,
            Status::QueryFailed => 4,
            Status::ChecksFailed => 1,
            Status::NotFound => 6,
            Status::ClusterFailed => 7,
            Status::Incomplete => 8,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    InsufficientSpans,
}

#[derive(Debug, Serialize)]
struct TallyOutput {
    revision: String,
    observed: u64,
    http_5xx: u64,
}

#[derive(Debug, Serialize)]
struct EvidenceOutput {
    trace_id: String,
    http_status: u16,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum WarningOutput {
    AllowanceBelowResolution,
    AllowanceWithinChance,
    FewSpansForP95,
}

#[derive(Debug, Serialize)]
struct IntervalOutput {
    low: f64,
    high: f64,
}

#[derive(Debug, Serialize)]
struct ResolutionOutput {
    resolution_pp: f64,
    interval_pp: IntervalOutput,
    warnings: Vec<WarningOutput>,
}

#[derive(Debug, Clone, Copy, Serialize)]
enum LatencyReason {
    #[serde(rename = "no_spans_without_5xx")]
    NoSpansWithout5xx,
}

/// The p95 latency of the spans without a 5xx of each revision, and its judgment.
#[derive(Debug, Serialize)]
struct LatencyOutput {
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<LatencyReason>,
    baseline_p95_ns: Option<u64>,
    candidate_p95_ns: Option<u64>,
    increase_pct: Option<f64>,
}

#[derive(Debug, Clone, Copy, Serialize)]
enum RegressionOutput {
    #[serde(rename = "http_5xx_rate")]
    Http5xxRate,
    #[serde(rename = "p95_latency")]
    P95Latency,
}

/// The latency of a route and the checks it failed, present only when a p95 limit is given and
/// the 5xx rate of the route is conclusive.
#[derive(Debug, Serialize)]
struct LatencyChecks {
    latency: LatencyOutput,
    regressions: Vec<RegressionOutput>,
}

#[derive(Debug, Serialize)]
struct ConfidenceOutput {
    method: &'static str,
    delta_upper_pp: Option<f64>,
    baseline_upper_pct: Option<f64>,
    candidate_upper_pct: Option<f64>,
    reason: &'static str,
}

#[derive(Debug, Serialize)]
pub struct PercentileOutput {
    percentile: u8,
    required: bool,
    status: Status,
    reason: &'static str,
    max_increase_pct: f64,
    baseline_count: u64,
    candidate_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    baseline_bounds_ms: Option<[u64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    candidate_bounds_ms: Option<[u64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    increase_bounds_pct: Option<[Option<f64>; 2]>,
    baseline_ns: Option<u64>,
    candidate_ns: Option<u64>,
    increase_pct: Option<f64>,
}

#[derive(Debug, Serialize)]
struct PolicyOutput {
    #[serde(skip)]
    rate_kind: Kind,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    percentiles: Vec<PercentileOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    probes_complete: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    confidence: Option<ConfidenceOutput>,
    relative: Status,
    ceiling_pct: Option<f64>,
    baseline: &'static str,
    candidate: &'static str,
}

impl From<crate::verdict::PercentileCheck> for PercentileOutput {
    fn from(p: crate::verdict::PercentileCheck) -> Self {
        Self {
            percentile: p.percentile,
            required: p.required,
            status: kind_status(p.kind),
            reason: p.reason,
            max_increase_pct: p.limit.nearest_f64(),
            baseline_count: p.baseline_count,
            candidate_count: p.candidate_count,
            baseline_bounds_ms: p.baseline_bounds_ms,
            candidate_bounds_ms: p.candidate_bounds_ms,
            increase_bounds_pct: p.baseline_bounds_ms.zip(p.candidate_bounds_ms).map(
                |([lo, hi], [low, high])| {
                    [
                        increase_pct(P95s {
                            baseline_ns: hi,
                            candidate_ns: low,
                        }),
                        increase_pct(P95s {
                            baseline_ns: lo,
                            candidate_ns: high,
                        }),
                    ]
                },
            ),
            baseline_ns: p.baseline_ns,
            candidate_ns: p.candidate_ns,
            increase_pct: p.baseline_ns.zip(p.candidate_ns).and_then(
                |(baseline_ns, candidate_ns)| {
                    increase_pct(P95s {
                        baseline_ns,
                        candidate_ns,
                    })
                },
            ),
        }
    }
}

impl From<crate::verdict::Assessment> for PolicyOutput {
    fn from(a: crate::verdict::Assessment) -> Self {
        Self {
            rate_kind: a.rate_kind,
            percentiles: a
                .percentiles
                .into_iter()
                .map(PercentileOutput::from)
                .collect(),
            probes_complete: a.incomplete_probes.then_some(false),
            confidence: a.confidence.map(|c| ConfidenceOutput {
                method: "fixed_one_sided_95_delta_hoeffding_absolute_cp_through_64_else_hoeffding",
                reason: c.reason,
                delta_upper_pp: c.delta_upper_pp,
                baseline_upper_pct: c.baseline_upper_pct,
                candidate_upper_pct: c.candidate_upper_pct,
            }),
            relative: kind_status(a.relative),
            ceiling_pct: a.ceiling_pct,
            baseline: a.baseline,
            candidate: a.candidate,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct CompareOutput {
    schema_version: u32,
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
    expected_per_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    metrics_settled: Option<bool>,
    baseline: TallyOutput,
    candidate: TallyOutput,
    #[serde(skip_serializing_if = "Option::is_none")]
    delta_pp: Option<f64>,
    max_delta_pp: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_p95_increase_pct: Option<f64>,
    #[serde(flatten)]
    resolution: Option<ResolutionOutput>,
    #[serde(flatten)]
    latency: Option<LatencyChecks>,
    #[serde(skip_serializing_if = "Option::is_none")]
    policy: Option<Box<PolicyOutput>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    coverage: Option<Box<CoverageOutput>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deadline: Option<Box<DeadlineOutput>>,
    evidence: Vec<EvidenceOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cluster: Option<Box<ClusterSidesOutput>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate_from: Option<RateSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    live: Option<LiveOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gate: Option<Box<GateOutput>>,
}

#[derive(Debug, Serialize)]
struct DeadlineSide {
    within: Option<u64>,
    total: u64,
    reason: &'static str,
}

#[derive(Debug, Serialize)]
struct DeadlineOutput {
    milliseconds: u64,
    min_within_pct: f64,
    baseline: DeadlineSide,
    candidate: DeadlineSide,
    status: Status,
    rate_status: Status,
}

fn deadline_output(
    sample: crate::domain::DeadlineSample,
    b: u64,
    c: u64,
    floor: u64,
    prior: Kind,
    policy: Option<&PolicyOutput>,
) -> (Kind, Box<DeadlineOutput>) {
    let result = crate::verdict::judge_deadline(&sample, b, c, floor);
    (
        prior.max(result.kind),
        Box::new(DeadlineOutput {
            milliseconds: sample.milliseconds.get(),
            min_within_pct: sample.minimum.value(),
            baseline: DeadlineSide {
                within: sample.baseline.ok(),
                total: b,
                reason: result.baseline_reason,
            },
            candidate: DeadlineSide {
                within: sample.candidate.ok(),
                total: c,
                reason: result.candidate_reason,
            },
            status: kind_status(result.kind),
            rate_status: kind_status(policy.map_or(prior, |p| p.rate_kind)),
        }),
    )
}

#[derive(Debug, Serialize)]
struct CoverageOutput {
    source: &'static str,
    traces: &'static str,
    reason: &'static str,
    baseline_pods: usize,
    candidate_pods: usize,
}

/// Where the requests of a `compare` were counted, when not from the spans.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RateSource {
    /// The cumulative histogram `http.server.request.duration`.
    Metrics,
    Prometheus,
    Clickhouse,
}

/// The window of live traffic that `compare --live` judged, as RFC 3339 times in UTC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveOutput {
    start: String,
    end: String,
}

/// What `gate` did after the verdict, and the test requests it sent.
#[derive(Debug, Serialize)]
pub struct GateOutput {
    action: GateActionOutput,
    dry_run: bool,
    applied: bool,
    requests: RequestsOutput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum GateActionOutput {
    Resume,
    Undo,
    None,
}

#[derive(Debug, Serialize)]
struct RequestsOutput {
    requested: u64,
    sent: u64,
    answered: u64,
}

/// The ReplicaSet of each side of `compare` in the Kubernetes mode, and whether the cluster
/// chose the revisions.
#[derive(Debug, Serialize)]
pub struct ClusterSidesOutput {
    chose_revisions: bool,
    baseline: Option<ReplicaSetOutput>,
    candidate: Option<ReplicaSetOutput>,
}

/// The verdict of one route of a `compare` of several routes.
#[derive(Debug, Serialize)]
pub struct RouteOutput {
    route: String,
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metrics_settled: Option<bool>,
    baseline: TallyOutput,
    candidate: TallyOutput,
    #[serde(skip_serializing_if = "Option::is_none")]
    delta_pp: Option<f64>,
    #[serde(flatten)]
    resolution: Option<ResolutionOutput>,
    #[serde(flatten)]
    latency: Option<LatencyChecks>,
    #[serde(skip_serializing_if = "Option::is_none")]
    policy: Option<Box<PolicyOutput>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    coverage: Option<Box<CoverageOutput>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deadline: Option<Box<DeadlineOutput>>,
    evidence: Vec<EvidenceOutput>,
    #[serde(skip)]
    kind: Kind,
}

/// The report of a `compare` of several routes: the worst status of the routes, the values
/// that every route shares, and the verdict of each route in the order given.
#[derive(Debug, Serialize)]
pub struct RoutesOutput {
    schema_version: u32,
    status: Status,
    expected_per_revision: u64,
    max_delta_pp: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_p95_increase_pct: Option<f64>,
    routes: Vec<RouteOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cluster: Option<ClusterSidesOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate_from: Option<RateSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    live: Option<LiveOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gate: Option<Box<GateOutput>>,
}

#[derive(Debug, Serialize)]
struct RevisionOutput {
    revision: String,
    observed: u64,
    http_5xx: u64,
    first_seen: String,
    last_seen: String,
}

#[derive(Debug, Serialize)]
pub struct RevisionsOutput {
    schema_version: u32,
    status: Status,
    revisions: Vec<RevisionOutput>,
}

#[derive(Debug, Serialize)]
struct ReplicaSetOutput {
    revision: u64,
    replicas: u32,
    ready_replicas: u32,
}

#[derive(Debug, Serialize)]
struct ClusterRevisionOutput {
    #[serde(flatten)]
    spans: RevisionOutput,
    replica_set: Option<ReplicaSetOutput>,
}

#[derive(Debug, Serialize)]
struct WithoutSpansOutput {
    revision: String,
    replica_set: ReplicaSetOutput,
}

#[derive(Debug, Serialize)]
pub struct ClusterRevisionsOutput {
    schema_version: u32,
    status: Status,
    revisions: Vec<ClusterRevisionOutput>,
    without_spans: Vec<WithoutSpansOutput>,
}

#[derive(Debug, Serialize)]
pub struct FailureOutput {
    schema_version: u32,
    status: Status,
    error: String,
}

#[derive(Debug, Serialize)]
struct ExceptionOutput {
    #[serde(rename = "type")]
    type_name: Option<String>,
    message: Option<String>,
}

#[derive(Debug, Serialize)]
struct SpanOutput {
    span_id: String,
    parent_span_id: Option<String>,
    name: String,
    kind: &'static str,
    service: Option<String>,
    start_time: String,
    duration_ns: u64,
    status_code: &'static str,
    status_message: Option<String>,
    http_status: Option<u16>,
    revision: Option<String>,
    exceptions: Vec<ExceptionOutput>,
}

#[derive(Debug, Serialize)]
pub struct TraceOutput {
    schema_version: u32,
    status: Status,
    trace_id: String,
    span_count: usize,
    truncated: bool,
    spans: Vec<SpanOutput>,
}

#[derive(Debug, Serialize)]
pub struct NotFoundOutput {
    schema_version: u32,
    status: Status,
    trace_id: String,
}

#[derive(Debug, Serialize)]
struct RevisionAnswersOutput {
    revision: Option<String>,
    answered: u64,
    statuses: BTreeMap<u16, u64>,
    evidence: Vec<EvidenceOutput>,
}

#[derive(Debug, Serialize)]
pub struct SendOutput {
    schema_version: u32,
    status: Status,
    run_id: String,
    requested: u64,
    sent: u64,
    answered: u64,
    truncated: bool,
    revisions: Vec<RevisionAnswersOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Output {
    Compare(CompareOutput),
    Routes(RoutesOutput),
    Revisions(RevisionsOutput),
    ClusterRevisions(ClusterRevisionsOutput),
    Doctor(DoctorOutput),
    Failure(FailureOutput),
    Trace(TraceOutput),
    NotFound(NotFoundOutput),
    Send(SendOutput),
}

#[derive(Debug)]
pub struct Report {
    pub status: Status,
    pub output: Output,
}

impl Report {
    /// A partial metric window can show a breach but cannot establish a pass.
    #[must_use]
    pub fn with_unsettled(mut self, routes: &[crate::domain::Route]) -> Self {
        if routes.is_empty() {
            return self;
        }
        match &mut self.output {
            Output::Compare(o) => {
                o.metrics_settled = Some(false);
                if o.status == Status::Pass {
                    o.status = Status::Inconclusive;
                }
                self.status = o.status;
            }
            Output::Routes(o) => {
                for route in &mut o.routes {
                    if routes.iter().any(|r| r.as_str() == route.route) {
                        route.metrics_settled = Some(false);
                        route.kind = route.kind.max(Kind::Inconclusive);
                        route.status = kind_status(route.kind);
                    }
                }
                o.status = kind_status(worst(o.routes.iter().map(|r| r.kind)));
                self.status = o.status;
            }
            _ => {}
        }
        self
    }

    /// The report of `compare` with the ReplicaSet of each side that the Kubernetes mode read.
    /// Another report, or `None`, leaves the report as it is.
    #[must_use]
    pub fn with_cluster(mut self, sides: Option<ClusterSides>) -> Self {
        let output = sides.map(|sides| ClusterSidesOutput {
            chose_revisions: sides.chose_revisions,
            baseline: sides.baseline.as_ref().map(replica_set_output),
            candidate: sides.candidate.as_ref().map(replica_set_output),
        });
        match &mut self.output {
            Output::Compare(compare) => compare.cluster = output.map(Box::new),
            Output::Routes(routes) => routes.cluster = output,
            _ => {}
        }
        self
    }

    /// The report of `compare` with the requests counted from HTTP request metrics. Another
    /// report is left as it is.
    #[must_use]
    pub fn counted_by_metrics(mut self) -> Self {
        match &mut self.output {
            Output::Compare(compare) => compare.rate_from = Some(RateSource::Metrics),
            Output::Routes(routes) => routes.rate_from = Some(RateSource::Metrics),
            _ => {}
        }
        self
    }

    #[must_use]
    pub fn aligned(mut self, source: RateSource, coverage: Vec<crate::domain::Coverage>) -> Self {
        let mut fields = coverage.into_iter().map(|c| {
            (
                Box::new(CoverageOutput {
                    source: match source {
                        RateSource::Clickhouse => "clickhouse",
                        RateSource::Prometheus => "prometheus",
                        RateSource::Metrics => "metrics",
                    },
                    traces: "not_requested",
                    reason: c.reason,
                    baseline_pods: c.baseline_pods,
                    candidate_pods: c.candidate_pods,
                }),
                c.deadline,
            )
        });
        let mismatch = || query_failed("Aligned metric route coverage mismatch");
        match &mut self.output {
            Output::Compare(o) => {
                o.rate_from = Some(source);
                let Some((coverage, sample)) = fields.next() else {
                    return mismatch();
                };
                o.coverage = Some(coverage);
                if let Some(sample) = sample {
                    let rate = match o.status {
                        Status::Pass => Kind::Pass,
                        Status::Regression => Kind::Regression,
                        _ => Kind::Inconclusive,
                    };
                    let (kind, deadline) = deadline_output(
                        sample,
                        o.baseline.observed,
                        o.candidate.observed,
                        o.expected_per_revision,
                        rate,
                        o.policy.as_deref(),
                    );
                    o.status = kind_status(kind);
                    self.status = o.status;
                    o.deadline = Some(deadline);
                }
            }
            Output::Routes(o) => {
                o.rate_from = Some(source);
                for r in &mut o.routes {
                    let Some((coverage, sample)) = fields.next() else {
                        return mismatch();
                    };
                    r.coverage = Some(coverage);
                    if let Some(sample) = sample {
                        let (kind, deadline) = deadline_output(
                            sample,
                            r.baseline.observed,
                            r.candidate.observed,
                            o.expected_per_revision,
                            r.kind,
                            r.policy.as_deref(),
                        );
                        r.kind = kind;
                        r.status = kind_status(kind);
                        r.deadline = Some(deadline);
                    }
                }
                o.status = kind_status(worst(o.routes.iter().map(|r| r.kind)));
                self.status = o.status;
            }
            _ => return mismatch(),
        }
        if fields.next().is_some() {
            return mismatch();
        }
        self
    }

    /// The report of `compare` of the live traffic of `window`. Another report is left as it
    /// is.
    #[must_use]
    pub fn live(mut self, window: LiveWindow) -> Self {
        let output = LiveOutput {
            start: window.start().to_string(),
            end: window.end().to_string(),
        };
        match &mut self.output {
            Output::Compare(compare) => compare.live = Some(output),
            Output::Routes(routes) => routes.live = Some(output),
            _ => {}
        }
        self
    }

    /// What `gate` does after this verdict: resume on `pass`, undo on `regression`, and
    /// nothing on any other status.
    pub fn gate_action(&self) -> GateAction {
        let compare_only = match &self.output {
            Output::Compare(o) => {
                o.coverage.is_some()
                    || o.policy.as_ref().is_some_and(|p| {
                        p.ceiling_pct.is_some() || p.probes_complete == Some(false)
                    })
            }
            Output::Routes(o) => {
                matches!(
                    o.rate_from,
                    Some(RateSource::Prometheus | RateSource::Clickhouse)
                ) || o.routes.iter().any(|r| {
                    r.policy.as_ref().is_some_and(|p| {
                        p.ceiling_pct.is_some() || p.probes_complete == Some(false)
                    })
                })
            }
            _ => false,
        };
        if compare_only {
            return GateAction::Nothing;
        }
        match self.status {
            Status::Pass => GateAction::Resume,
            Status::Regression => GateAction::Undo,
            _ => GateAction::Nothing,
        }
    }

    /// The report of `compare` with what `gate` did. Another report is left as it is.
    #[must_use]
    pub fn with_gate(mut self, run: GateRun) -> Self {
        let output = GateOutput {
            action: match run.action {
                GateAction::Resume => GateActionOutput::Resume,
                GateAction::Undo => GateActionOutput::Undo,
                GateAction::Nothing => GateActionOutput::None,
            },
            dry_run: run.dry_run,
            applied: run.applied,
            requests: RequestsOutput {
                requested: run.requested,
                sent: run.sent,
                answered: run.answered,
            },
        };
        match &mut self.output {
            Output::Compare(compare) => compare.gate = Some(Box::new(output)),
            Output::Routes(routes) => routes.gate = Some(Box::new(output)),
            _ => {}
        }
        self
    }

    /// The report as one line of JSON: what the command prints with `--output json`.
    pub fn json(&self) -> serde_json::Result<String> {
        serde_json::to_string(&self.output)
    }
}

fn tally_output(tally: &RevisionTally) -> TallyOutput {
    TallyOutput {
        revision: tally.revision.to_string(),
        observed: tally.observed,
        http_5xx: tally.http_5xx,
    }
}

fn evidence_output(evidence: &[Evidence]) -> Vec<EvidenceOutput> {
    evidence
        .iter()
        .map(|e| EvidenceOutput {
            trace_id: e.trace_id.as_str().to_owned(),
            http_status: e.http_status.code(),
        })
        .collect()
}

fn resolution_output(resolution: &Resolution) -> ResolutionOutput {
    let (low, high) = resolution.interval_pp;
    ResolutionOutput {
        resolution_pp: resolution.per_failure_pp,
        interval_pp: IntervalOutput { low, high },
        warnings: resolution
            .warnings
            .iter()
            .map(|warning| match warning {
                Warning::AllowanceBelowResolution => WarningOutput::AllowanceBelowResolution,
                Warning::AllowanceWithinChance => WarningOutput::AllowanceWithinChance,
                Warning::FewSpansForP95 => WarningOutput::FewSpansForP95,
            })
            .collect(),
    }
}

fn kind_status(kind: Kind) -> Status {
    match kind {
        Kind::Pass => Status::Pass,
        Kind::Inconclusive => Status::Inconclusive,
        Kind::Regression => Status::Regression,
    }
}

/// The reason, the difference, and the resolution of a verdict, each when it has one.
fn verdict_parts(verdict: &Verdict) -> (Option<Reason>, Option<f64>, Option<&Resolution>) {
    match verdict {
        Verdict::Pass {
            delta_pp,
            resolution,
        }
        | Verdict::Regression {
            delta_pp,
            resolution,
        } => (None, Some(*delta_pp), Some(resolution)),
        Verdict::Inconclusive {
            reason: InconclusiveReason::InsufficientSpans,
        } => (Some(Reason::InsufficientSpans), None, None),
    }
}

/// The increase of the candidate p95 over the baseline p95, in percent of the baseline p95.
/// A baseline p95 of 0 has none.
fn increase_pct(p95s: P95s) -> Option<f64> {
    let (b, c) = (p95s.baseline_ns, p95s.candidate_ns);
    let percent = |rise: u64| rise as f64 * 100.0 / b as f64;
    (b > 0).then(|| match c.checked_sub(b) {
        Some(rise) => percent(rise),
        None => -percent(b - c),
    })
}

fn latency_output(latency: Latency) -> LatencyOutput {
    let judged = |status, p95s: P95s| LatencyOutput {
        status,
        reason: None,
        baseline_p95_ns: Some(p95s.baseline_ns),
        candidate_p95_ns: Some(p95s.candidate_ns),
        increase_pct: increase_pct(p95s),
    };
    match latency {
        Latency::Pass(p95s) => judged(Status::Pass, p95s),
        Latency::Regression(p95s) => judged(Status::Regression, p95s),
        Latency::Inconclusive {
            baseline_p95_ns,
            candidate_p95_ns,
        } => LatencyOutput {
            status: Status::Inconclusive,
            reason: Some(LatencyReason::NoSpansWithout5xx),
            baseline_p95_ns,
            candidate_p95_ns,
            increase_pct: None,
        },
    }
}

fn latency_checks(judged: &RouteVerdict) -> Option<LatencyChecks> {
    judged.latency.map(|latency| LatencyChecks {
        latency: latency_output(latency),
        regressions: judged
            .regressions()
            .into_iter()
            .map(|check| match check {
                VerdictCheck::Http5xxRate => RegressionOutput::Http5xxRate,
                VerdictCheck::P95Latency => RegressionOutput::P95Latency,
            })
            .collect(),
    })
}

/// The report of `compare` for one route whose latency is not judged. Its status and exit code
/// come from the kind of verdict alone: the warnings of a compared verdict are fields of the
/// report and change neither.
pub fn verdict(
    verdict: &Verdict,
    baseline: &RevisionTally,
    candidate: &RevisionTally,
    evidence: &[Evidence],
    expected_per_revision: NonZeroU64,
    max_delta_pp: MaxDeltaPp,
) -> Report {
    if baseline.populations(candidate).is_none() {
        return query_failed("Invalid revision pair or HTTP counts");
    }
    let status = kind_status(verdict.kind());
    one_route(
        status,
        verdict,
        None,
        (baseline, candidate, evidence),
        expected_per_revision,
        (max_delta_pp, None),
    )
}

/// The report of one route: the rate verdict, the latency checks when they were made, and the
/// counts and evidence. `status` is the worst kind of the checks.
fn one_route(
    status: Status,
    verdict: &Verdict,
    latency: Option<LatencyChecks>,
    (baseline, candidate, evidence): (&RevisionTally, &RevisionTally, &[Evidence]),
    expected_per_revision: NonZeroU64,
    (max_delta_pp, max_p95_increase_pct): (MaxDeltaPp, Option<MaxP95IncreasePct>),
) -> Report {
    let (reason, delta_pp, resolution) = verdict_parts(verdict);
    Report {
        status,
        output: Output::Compare(CompareOutput {
            schema_version: SCHEMA_VERSION,
            status,
            reason,
            expected_per_revision: expected_per_revision.get(),
            metrics_settled: None,
            baseline: tally_output(baseline),
            candidate: tally_output(candidate),
            delta_pp,
            max_delta_pp: max_delta_pp.nearest_f64(),
            max_p95_increase_pct: max_p95_increase_pct.map(MaxP95IncreasePct::nearest_f64),
            resolution: resolution.map(resolution_output),
            latency,
            policy: None,
            coverage: None,
            deadline: None,
            evidence: evidence_output(evidence),
            cluster: None,
            gate: None,
            rate_from: None,
            live: None,
        }),
    }
}

fn route_output(
    judged: &RouteVerdict,
    assessment: Option<crate::verdict::Assessment>,
) -> RouteOutput {
    let kind = assessment
        .as_ref()
        .map_or_else(|| judged.kind(), |a| a.kind);
    let (reason, delta_pp, resolution) = verdict_parts(&judged.verdict);
    RouteOutput {
        route: judged.route.as_str().to_owned(),
        status: kind_status(kind),
        reason,
        metrics_settled: None,
        baseline: tally_output(&judged.baseline),
        candidate: tally_output(&judged.candidate),
        delta_pp,
        resolution: resolution.map(resolution_output),
        latency: latency_checks(judged),
        coverage: None,
        deadline: None,
        policy: assessment.map(|a| Box::new(a.into())),
        evidence: evidence_output(&judged.evidence),
        kind,
    }
}

/// The report of `compare`. One route gives the report of its verdict alone. Several routes
/// give the worst status of their verdicts, whose exit code is the exit code of the run, and
/// the verdict of each route in the order given. The status of a route is the worst kind of
/// its checks: the 5xx rate, and the p95 latency when `max_p95_increase_pct` is given.
pub fn compare(
    judged: &[RouteVerdict],
    expected_per_revision: NonZeroU64,
    max_delta_pp: MaxDeltaPp,
    max_p95_increase_pct: Option<MaxP95IncreasePct>,
) -> Report {
    compare_with_policy(
        judged,
        expected_per_revision,
        max_delta_pp,
        max_p95_increase_pct,
        Default::default(),
    )
}

pub fn compare_with_policy(
    judged: &[RouteVerdict],
    expected_per_revision: NonZeroU64,
    max_delta_pp: MaxDeltaPp,
    max_p95_increase_pct: Option<MaxP95IncreasePct>,
    policy: crate::verdict::Policy,
) -> Report {
    if judged
        .iter()
        .any(|r| r.baseline.populations(&r.candidate).is_none())
    {
        return query_failed("Invalid revision pair or HTTP counts");
    }
    compare_assessed(
        judged.iter().map(|route| {
            (
                route,
                policy.assess(route, expected_per_revision, max_delta_pp),
            )
        }),
        expected_per_revision,
        max_delta_pp,
        max_p95_increase_pct,
    )
}

pub fn compare_observations(
    observations: Vec<crate::domain::RouteObservation>,
    expected: NonZeroU64,
    margin: MaxDeltaPp,
    legacy: Option<MaxP95IncreasePct>,
    policy: crate::verdict::Policy,
    selected: Option<crate::verdict::Percentiles>,
) -> Report {
    compare_samples(
        observations,
        expected,
        margin,
        legacy,
        policy,
        selected,
        None,
    )
}

pub fn compare_samples(
    observations: Vec<crate::domain::RouteObservation>,
    expected: NonZeroU64,
    margin: MaxDeltaPp,
    legacy: Option<MaxP95IncreasePct>,
    policy: crate::verdict::Policy,
    selected: Option<crate::verdict::Percentiles>,
    histograms: Option<Vec<crate::domain::HistogramPair>>,
) -> Report {
    let Some(mut selected) = selected else {
        let judged = crate::verdict::judge_routes(observations, expected, margin, legacy);
        return compare_with_policy(&judged, expected, margin, legacy, policy);
    };
    if observations.iter().any(|r| {
        r.observation
            .baseline
            .populations(&r.observation.candidate)
            .is_none()
    }) {
        return query_failed("Invalid revision pair or HTTP counts");
    }
    if let Some(limit) = legacy {
        if selected.p95.is_some() {
            return query_failed("Conflicting p95 checks");
        }
        selected.p95 = Some((limit, true));
    }
    let checks: Vec<_> = if let Some(pairs) = histograms {
        if pairs.len() != observations.len() {
            return query_failed("Aligned histogram route count mismatch");
        }
        observations
            .iter()
            .zip(pairs)
            .map(|(r, pair)| selected.live(&r.observation, expected, &pair))
            .collect()
    } else {
        observations
            .iter()
            .map(|r| selected.evaluate(&r.observation, expected))
            .collect()
    };
    let judged = crate::verdict::judge_routes(observations, expected, margin, None);
    let assessed = judged
        .iter()
        .zip(checks)
        .map(|(route, checks)| (route, policy.assess_with(route, expected, margin, checks)));
    compare_assessed(assessed, expected, margin, None)
}

fn compare_assessed<'a>(
    mut judged: impl ExactSizeIterator<Item = (&'a RouteVerdict, Option<crate::verdict::Assessment>)>,
    expected_per_revision: NonZeroU64,
    max_delta_pp: MaxDeltaPp,
    max_p95_increase_pct: Option<MaxP95IncreasePct>,
) -> Report {
    if judged.len() == 1
        && let Some((one, assessment)) = judged.next()
    {
        let mut report = one_route(
            kind_status(assessment.as_ref().map_or_else(|| one.kind(), |a| a.kind)),
            &one.verdict,
            latency_checks(one),
            (&one.baseline, &one.candidate, &one.evidence),
            expected_per_revision,
            (max_delta_pp, max_p95_increase_pct),
        );
        if let Output::Compare(out) = &mut report.output {
            out.policy = assessment.map(|a| Box::new(a.into()));
        }
        return report;
    }
    if judged.len() == 0 {
        return query_failed("No observed routes");
    }
    let routes: Vec<_> = judged
        .map(|(route, assessment)| route_output(route, assessment))
        .collect();
    let status = kind_status(worst(routes.iter().map(|r| r.kind)));
    Report {
        status,
        output: Output::Routes(RoutesOutput {
            schema_version: SCHEMA_VERSION,
            status,
            expected_per_revision: expected_per_revision.get(),
            max_delta_pp: max_delta_pp.nearest_f64(),
            max_p95_increase_pct: max_p95_increase_pct.map(MaxP95IncreasePct::nearest_f64),
            routes,
            cluster: None,
            gate: None,
            rate_from: None,
            live: None,
        }),
    }
}

fn revision_output(summary: &RevisionSummary) -> RevisionOutput {
    RevisionOutput {
        revision: summary.tally.revision.to_string(),
        observed: summary.tally.observed,
        http_5xx: summary.tally.http_5xx,
        first_seen: summary.first_seen.to_string(),
        last_seen: summary.last_seen.to_string(),
    }
}

fn replica_set_output(state: &ReplicaSetState) -> ReplicaSetOutput {
    ReplicaSetOutput {
        revision: state.revision.get(),
        replicas: state.replicas,
        ready_replicas: state.ready_replicas,
    }
}

pub fn revisions(summaries: &[RevisionSummary]) -> Report {
    let status = Status::Ok;
    Report {
        status,
        output: Output::Revisions(RevisionsOutput {
            schema_version: SCHEMA_VERSION,
            status,
            revisions: summaries.iter().map(revision_output).collect(),
        }),
    }
}

/// The `revisions` report of the Kubernetes mode.
pub fn cluster_revisions(view: &ClusterView) -> Report {
    let status = Status::Ok;
    Report {
        status,
        output: Output::ClusterRevisions(ClusterRevisionsOutput {
            schema_version: SCHEMA_VERSION,
            status,
            revisions: view
                .revisions
                .iter()
                .map(|r| ClusterRevisionOutput {
                    spans: revision_output(&r.summary),
                    replica_set: r.replica_set.as_ref().map(replica_set_output),
                })
                .collect(),
            without_spans: view
                .without_spans
                .iter()
                .map(|r| WithoutSpansOutput {
                    revision: r.revision.to_string(),
                    replica_set: replica_set_output(&r.replica_set),
                })
                .collect(),
        }),
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum CheckOutcome {
    Ok,
    Failed,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum CheckOutput {
    SpansFound {
        name: &'static str,
        result: CheckOutcome,
        spans: u64,
    },
    Span {
        name: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        attribute: Option<String>,
        result: CheckOutcome,
        failing: u64,
        trace_ids: Vec<String>,
    },
}

#[derive(Debug, Serialize)]
pub struct DoctorOutput {
    schema_version: u32,
    status: Status,
    truncated: bool,
    checks: Vec<CheckOutput>,
}

fn check_name(check: Check) -> &'static str {
    match check {
        Check::RevisionHash => "revision_hash",
        Check::RunId => "run_id",
        Check::StatusCode => "status_code",
        Check::SpanName => "span_name",
    }
}

fn check_attribute(check: Check, attributes: &AttributeNames) -> Option<String> {
    let attribute = match check {
        Check::RevisionHash => &attributes.revision,
        Check::RunId => &attributes.run_id,
        Check::StatusCode => &attributes.status,
        Check::SpanName => return None,
    };
    Some(attribute.as_str().to_owned())
}

fn outcome(ok: bool) -> CheckOutcome {
    if ok {
        CheckOutcome::Ok
    } else {
        CheckOutcome::Failed
    }
}

/// The names of the checks that failed, in the order of the report.
pub fn failed_checks(diagnosis: &Diagnosis) -> Vec<&'static str> {
    let found = (diagnosis.spans == 0).then_some("spans_found");
    let failed = diagnosis
        .checks
        .iter()
        .filter(|c| !c.is_ok())
        .map(|c| check_name(c.check));
    found.into_iter().chain(failed).collect()
}

/// The report of `revgate doctor`. Each check of an attribute names the attribute that it read.
pub fn doctor(diagnosis: &Diagnosis, attributes: &AttributeNames) -> Report {
    let status = if diagnosis.is_ok() {
        Status::Ok
    } else {
        Status::ChecksFailed
    };
    let found = CheckOutput::SpansFound {
        name: "spans_found",
        result: outcome(diagnosis.spans > 0),
        spans: diagnosis.spans,
    };
    let checks = diagnosis.checks.iter().map(|c| CheckOutput::Span {
        name: check_name(c.check),
        attribute: check_attribute(c.check, attributes),
        result: outcome(c.is_ok()),
        failing: c.failing,
        trace_ids: c.examples.iter().map(|t| t.as_str().to_owned()).collect(),
    });
    Report {
        status,
        output: Output::Doctor(DoctorOutput {
            schema_version: SCHEMA_VERSION,
            status,
            truncated: diagnosis.truncated,
            checks: std::iter::once(found).chain(checks).collect(),
        }),
    }
}

/// The report of one trace: `ok` with its bounded spans, or `not_found` when the trace store holds no
/// span of it.
pub fn trace(view: &TraceView) -> Report {
    let trace_id = view.trace_id.as_str().to_owned();
    if view.spans.is_empty() {
        let status = Status::NotFound;
        return Report {
            status,
            output: Output::NotFound(NotFoundOutput {
                schema_version: SCHEMA_VERSION,
                status,
                trace_id,
            }),
        };
    }
    let status = Status::Ok;
    Report {
        status,
        output: Output::Trace(TraceOutput {
            schema_version: SCHEMA_VERSION,
            status,
            trace_id,
            span_count: view.span_count,
            truncated: view.truncated,
            spans: view
                .spans
                .iter()
                .map(|span| SpanOutput {
                    span_id: span.span_id.as_str().to_owned(),
                    parent_span_id: span
                        .parent_span_id
                        .as_ref()
                        .map(|id| id.as_str().to_owned()),
                    name: span.name.clone(),
                    kind: kind_name(span.kind),
                    service: span.service.clone(),
                    start_time: span.start_time.to_string(),
                    duration_ns: span.duration_ns,
                    status_code: status_name(span.status),
                    status_message: span.status_message.clone(),
                    http_status: span.http_status.map(|s| s.code()),
                    revision: span.revision.as_ref().map(ToString::to_string),
                    exceptions: span
                        .exceptions
                        .iter()
                        .map(|exception| ExceptionOutput {
                            type_name: exception.type_name.clone(),
                            message: exception.message.clone(),
                        })
                        .collect(),
                })
                .collect(),
        }),
    }
}

fn kind_name(kind: SpanKind) -> &'static str {
    match kind {
        SpanKind::Unspecified => "unspecified",
        SpanKind::Internal => "internal",
        SpanKind::Server => "server",
        SpanKind::Client => "client",
        SpanKind::Producer => "producer",
        SpanKind::Consumer => "consumer",
    }
}

fn status_name(status: SpanStatus) -> &'static str {
    match status {
        SpanStatus::Unset => "unset",
        SpanStatus::Ok => "ok",
        SpanStatus::Error => "error",
    }
}

/// The report of one `send` run: `ok` when every requested request got a response,
/// `incomplete` with the first error otherwise.
pub fn send(run_id: &RunId, tally: &SendTally) -> Report {
    let (status, error) = if tally.is_complete() {
        (Status::Ok, None)
    } else {
        let error = tally.first_error.clone().unwrap_or_else(|| {
            format!(
                "the timeout ran out after sending {} of {} requests",
                tally.sent, tally.requested
            )
        });
        (Status::Incomplete, Some(error))
    };
    Report {
        status,
        output: Output::Send(SendOutput {
            schema_version: SCHEMA_VERSION,
            status,
            run_id: run_id.to_string(),
            requested: tally.requested,
            sent: tally.sent,
            answered: tally.answered,
            truncated: tally.truncated,
            revisions: tally
                .revisions
                .iter()
                .map(|r| RevisionAnswersOutput {
                    revision: r.revision.as_ref().map(ToString::to_string),
                    answered: r.answered,
                    statuses: r.statuses.clone(),
                    evidence: evidence_output(&r.evidence),
                })
                .collect(),
            error,
        }),
    }
}

pub fn query_failed(error: &str) -> Report {
    failure(Status::QueryFailed, error)
}

/// The report of a Kubernetes API request that failed or a response that could not be read.
pub fn cluster_failed(error: &str) -> Report {
    failure(Status::ClusterFailed, error)
}

fn failure(status: Status, error: &str) -> Report {
    Report {
        status,
        output: Output::Failure(FailureOutput {
            schema_version: SCHEMA_VERSION,
            status,
            error: error.to_owned(),
        }),
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod properties {
    use proptest::prelude::*;
    use proptest::test_runner::Config;
    use serde_json::Value;

    use super::*;
    use crate::diagnosis::CheckResult;
    use crate::domain::{
        AttributeName, ClusterRevision, ClusterSummary, ClusterView, HttpStatus, ReplicaSetState,
        Routes, ServerSpan, Timestamp, allowances,
    };
    use crate::verdict::evidence;

    const STATUS_TABLE: [(&str, u8); 9] = [
        ("ok", 0),
        ("pass", 0),
        ("regression", 1),
        ("checks_failed", 1),
        ("inconclusive", 3),
        ("query_failed", 4),
        ("not_found", 6),
        ("cluster_failed", 7),
        ("incomplete", 8),
    ];

    fn config() -> Config {
        Config {
            failure_persistence: None,
            ..Config::default()
        }
    }

    fn validator() -> jsonschema::Validator {
        jsonschema::validator_for(&serde_json::from_str(COMPARE_SCHEMA).unwrap()).unwrap()
    }

    fn revisions_validator() -> jsonschema::Validator {
        jsonschema::validator_for(&serde_json::from_str(REVISIONS_SCHEMA).unwrap()).unwrap()
    }

    fn doctor_validator() -> jsonschema::Validator {
        jsonschema::validator_for(&serde_json::from_str(DOCTOR_SCHEMA).unwrap()).unwrap()
    }

    const CHECK_NAMES: [(Check, &str); 4] = [
        (Check::RevisionHash, "revision_hash"),
        (Check::RunId, "run_id"),
        (Check::StatusCode, "status_code"),
        (Check::SpanName, "span_name"),
    ];

    fn attribute_names() -> impl Strategy<Value = AttributeNames> {
        let name = || "[A-Za-z0-9./_-]{1,40}".prop_map(|s| s.parse::<AttributeName>().unwrap());
        (name(), name(), name()).prop_map(|(revision, run_id, status)| AttributeNames {
            revision,
            run_id,
            status,
        })
    }

    fn diagnosis() -> impl Strategy<Value = Diagnosis> {
        let result = (
            any::<bool>(),
            1u64..,
            proptest::collection::btree_set("[0-9a-fA-F]{32}", 1..=3),
        );
        (
            any::<bool>(),
            0u64..3,
            any::<bool>(),
            any::<bool>(),
            proptest::collection::vec(result, 4),
        )
            .prop_map(|(with_run_id, spans, large, truncated, results)| {
                let spans = if large {
                    spans.saturating_add(u64::MAX - 2)
                } else {
                    spans
                };
                let checks = if spans == 0 {
                    Vec::new()
                } else {
                    Check::all(with_run_id)
                        .into_iter()
                        .zip(results)
                        .map(|(check, (passed, failing, traces))| CheckResult {
                            check,
                            failing: if passed { 0 } else { failing },
                            examples: if passed {
                                Vec::new()
                            } else {
                                traces.into_iter().map(|t| t.parse().unwrap()).collect()
                            },
                        })
                        .collect()
                };
                Diagnosis {
                    spans,
                    truncated: truncated && spans > 0,
                    checks,
                }
            })
    }

    fn summaries() -> impl Strategy<Value = Vec<RevisionSummary>> {
        let summary = (tally(), any::<i64>(), any::<i64>()).prop_map(|(mut tally, a, b)| {
            tally.observed = tally.observed.max(1);
            tally.http_5xx %= tally.observed.saturating_add(1);
            RevisionSummary {
                tally,
                first_seen: Timestamp::from_unix_nanos(a.min(b)),
                last_seen: Timestamp::from_unix_nanos(a.max(b)),
            }
        });
        proptest::collection::vec(summary, 0..6)
    }

    fn replica_set_state() -> impl Strategy<Value = ReplicaSetState> {
        (1u64.., any::<u32>(), any::<u32>()).prop_map(|(revision, replicas, ready_replicas)| {
            ReplicaSetState {
                revision: NonZeroU64::new(revision).unwrap(),
                replicas,
                ready_replicas,
            }
        })
    }

    fn cluster_view() -> impl Strategy<Value = ClusterView> {
        let served = summaries().prop_flat_map(|summaries| {
            let count = summaries.len();
            (
                Just(summaries),
                proptest::collection::vec(proptest::option::of(replica_set_state()), count),
            )
        });
        let apart = proptest::collection::vec(("[A-Za-z0-9._-]{1,63}", replica_set_state()), 0..4);
        (served, apart).prop_map(|((summaries, states), apart)| ClusterView {
            revisions: summaries
                .into_iter()
                .zip(states)
                .map(|(summary, replica_set)| ClusterSummary {
                    summary,
                    replica_set,
                })
                .collect(),
            without_spans: apart
                .into_iter()
                .map(|(hash, replica_set)| ClusterRevision {
                    revision: hash.parse().unwrap(),
                    replica_set,
                })
                .collect(),
        })
    }

    fn replica_set_json(state: &ReplicaSetState) -> Value {
        serde_json::json!({
            "revision": state.revision.get(),
            "replicas": state.replicas,
            "ready_replicas": state.ready_replicas,
        })
    }

    fn warning_name(warning: Warning) -> &'static str {
        match warning {
            Warning::AllowanceBelowResolution => "allowance_below_resolution",
            Warning::AllowanceWithinChance => "allowance_within_chance",
            Warning::FewSpansForP95 => "few_spans_for_p95",
        }
    }

    fn table_exit_code(status: &str) -> Option<u8> {
        STATUS_TABLE
            .iter()
            .find(|(name, _)| *name == status)
            .map(|(_, code)| *code)
    }

    fn check(report: &Report, want_status: &str) -> Result<(), TestCaseError> {
        let output = serde_json::to_value(&report.output).unwrap();
        let errors: Vec<String> = validator()
            .iter_errors(&output)
            .map(|e| e.to_string())
            .collect();
        prop_assert!(errors.is_empty(), "{output}: {errors:?}");
        prop_assert_eq!(&output["status"], want_status);
        prop_assert_eq!(
            serde_json::to_value(report.status).unwrap(),
            Value::from(want_status)
        );
        prop_assert_eq!(
            Some(report.status.exit_code()),
            table_exit_code(want_status)
        );
        Ok(())
    }

    fn tally() -> impl Strategy<Value = RevisionTally> {
        ("[A-Za-z0-9._-]{1,63}", any::<u64>(), any::<u64>()).prop_map(
            |(revision, observed, http_5xx)| RevisionTally {
                revision: revision.parse().unwrap(),
                observed,
                http_5xx: http_5xx.min(observed),
            },
        )
    }

    fn resolution() -> impl Strategy<Value = Resolution> {
        let points = prop_oneof![Just(-100.0), -100.0f64..=100.0, Just(100.0)];
        (
            prop_oneof![Just(100.0 / u64::MAX as f64), f64::MIN_POSITIVE..=100.0],
            points.clone(),
            points,
            proptest::sample::subsequence(
                vec![
                    Warning::AllowanceBelowResolution,
                    Warning::AllowanceWithinChance,
                ],
                0..=2,
            ),
        )
            .prop_map(|(per_failure_pp, a, b, warnings)| Resolution {
                per_failure_pp,
                interval_pp: (a.min(b), a.max(b)),
                warnings,
            })
    }

    fn verdict() -> impl Strategy<Value = Verdict> {
        let delta = prop_oneof![
            any::<f64>().prop_filter("finite", |d| d.is_finite()),
            -100.0f64..=100.0
        ];
        prop_oneof![
            (delta.clone(), resolution()).prop_map(|(delta_pp, resolution)| Verdict::Pass {
                delta_pp,
                resolution
            }),
            (delta, resolution()).prop_map(|(delta_pp, resolution)| Verdict::Regression {
                delta_pp,
                resolution
            }),
            Just(Verdict::Inconclusive {
                reason: InconclusiveReason::InsufficientSpans
            }),
        ]
    }

    fn failures() -> impl Strategy<Value = Vec<ServerSpan>> {
        proptest::collection::vec(("[0-9a-fA-F]{32}", "[0-9a-f]{16}", 500u16..=599), 0..8).prop_map(
            |spans| {
                spans
                    .into_iter()
                    .map(|(trace_id, span_id, http_status)| ServerSpan {
                        trace_id: trace_id.parse().unwrap(),
                        span_id: span_id.parse().unwrap(),
                        revision: "cand".parse().unwrap(),
                        http_status: HttpStatus::try_from(http_status).unwrap(),
                        duration_ns: None,
                    })
                    .collect()
            },
        )
    }

    fn route_verdicts() -> impl Strategy<Value = Vec<RouteVerdict>> {
        proptest::collection::btree_set(
            prop_oneof!["[ -~]{1,40}", "[a-z]{1,3}", "\\PC{1,100}"],
            1..=Routes::MAX,
        )
        .prop_map(|names| names.into_iter().collect::<Vec<String>>())
        .prop_shuffle()
        .prop_flat_map(|names| {
            let judged = proptest::collection::vec(
                (verdict(), tally(), tally(), failures())
                    .prop_filter("distinct revisions", |(_, b, c, _)| {
                        b.revision != c.revision
                    }),
                names.len(),
            );
            (Just(names), judged)
        })
        .prop_map(|(names, judged)| {
            let routes =
                Routes::new(names.iter().map(|name| name.parse().unwrap()).collect()).unwrap();
            routes
                .as_slice()
                .iter()
                .zip(judged)
                .map(
                    |(route, (verdict, baseline, candidate, failures))| RouteVerdict {
                        route: route.clone(),
                        verdict,
                        latency: None,
                        baseline,
                        candidate,
                        evidence: evidence(failures),
                    },
                )
                .collect()
        })
    }

    fn latency() -> impl Strategy<Value = Latency> {
        let p95s = (any::<u64>(), any::<u64>()).prop_map(|(baseline_ns, candidate_ns)| P95s {
            baseline_ns,
            candidate_ns,
        });
        prop_oneof![
            p95s.clone().prop_map(Latency::Pass),
            p95s.prop_map(Latency::Regression),
            (proptest::option::of(any::<u64>()), any::<bool>()).prop_map(|(p95, baseline)| {
                if baseline {
                    Latency::Inconclusive {
                        baseline_p95_ns: None,
                        candidate_p95_ns: p95,
                    }
                } else {
                    Latency::Inconclusive {
                        baseline_p95_ns: p95,
                        candidate_p95_ns: None,
                    }
                }
            }),
        ]
    }

    fn with_latency(judged: Vec<RouteVerdict>) -> impl Strategy<Value = Vec<RouteVerdict>> {
        let count = judged.len();
        (
            Just(judged),
            proptest::collection::vec((latency(), any::<bool>()), count),
        )
            .prop_map(|(judged, latencies)| {
                judged
                    .into_iter()
                    .zip(latencies)
                    .map(|(mut judged, (latency, few))| {
                        if let Verdict::Pass { resolution, .. }
                        | Verdict::Regression { resolution, .. } = &mut judged.verdict
                        {
                            if few && latency.kind() != Kind::Inconclusive {
                                resolution.warnings.push(Warning::FewSpansForP95);
                            }
                            judged.latency = Some(latency);
                        }
                        judged
                    })
                    .collect()
            })
    }

    fn status_name(kind: Kind) -> &'static str {
        match kind {
            Kind::Pass => "pass",
            Kind::Inconclusive => "inconclusive",
            Kind::Regression => "regression",
        }
    }

    #[test]
    fn the_increase_of_the_p95_is_signed_and_absent_for_a_baseline_of_0() {
        let increase = |baseline_ns, candidate_ns| {
            increase_pct(P95s {
                baseline_ns,
                candidate_ns,
            })
        };
        assert_eq!(increase(100, 150), Some(50.0));
        assert_eq!(increase(200, 150), Some(-25.0));
        assert_eq!(increase(200, 200), Some(0.0));
        assert_eq!(increase(u64::MAX, 0), Some(-100.0));
        assert_eq!(increase(0, 5), None);
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn a_report_of_routes_matches_the_schema_has_the_worst_status_and_each_route_as_alone(
            judged in route_verdicts(),
            expected in 1u64..,
            allowance in allowances::valid(),
        ) {
            let expected = NonZeroU64::new(expected).unwrap();
            let allowance: MaxDeltaPp = allowances::text(allowance).parse().unwrap();
            let report = compare(&judged, expected, allowance, None);
            let want = judged.iter().map(|j| j.verdict.kind()).max().unwrap();
            check(&report, status_name(want))?;
            let output = serde_json::to_value(&report.output).unwrap();
            let alone: Vec<Value> = judged
                .iter()
                .map(|j| {
                    let report = super::verdict(&j.verdict, &j.baseline, &j.candidate, &j.evidence, expected, allowance);
                    serde_json::to_value(&report.output).unwrap()
                })
                .collect();
            if let [one] = alone.as_slice() {
                prop_assert_eq!(&output, one);
                prop_assert!(output.get("routes").is_none(), "{output}");
            } else {
                for field in ["schema_version", "expected_per_revision", "max_delta_pp"] {
                    prop_assert_eq!(&output[field], &alone[0][field]);
                }
                let routes = output["routes"].as_array().unwrap();
                prop_assert_eq!(routes.len(), judged.len());
                for ((route, judged), mut alone) in routes.iter().zip(&judged).zip(alone) {
                    let fields = alone.as_object_mut().unwrap();
                    for field in ["schema_version", "expected_per_revision", "max_delta_pp"] {
                        fields.remove(field);
                    }
                    fields.insert("route".to_owned(), Value::from(judged.route.as_str()));
                    prop_assert_eq!(route, &alone);
                }
            }
        }

        #[test]
        fn a_report_with_a_p95_limit_matches_the_schema_and_has_the_worst_status_of_the_checks(
            judged in route_verdicts().prop_flat_map(with_latency),
            expected in 1u64..,
            allowance in allowances::valid(),
            limit in allowances::valid(),
        ) {
            let expected = NonZeroU64::new(expected).unwrap();
            let allowance: MaxDeltaPp = allowances::text(allowance).parse().unwrap();
            let limit: MaxP95IncreasePct = allowances::text(limit).parse().unwrap();
            let report = compare(&judged, expected, allowance, Some(limit));
            let kinds: Vec<Kind> = judged
                .iter()
                .map(|j| j.verdict.kind().max(j.latency.map_or(Kind::Pass, |l| l.kind())))
                .collect();
            check(&report, status_name(kinds.iter().copied().max().unwrap()))?;
            let output = serde_json::to_value(&report.output).unwrap();
            prop_assert_eq!(&output["max_p95_increase_pct"], &Value::from(limit.nearest_f64()));
            let routes = match output.get("routes") {
                Some(routes) => routes.as_array().unwrap().clone(),
                None => vec![output.clone()],
            };
            for ((route, judged), kind) in routes.iter().zip(&judged).zip(kinds) {
                prop_assert_eq!(&route["status"], status_name(kind));
                let Some(latency) = judged.latency else {
                    prop_assert!(route.get("latency").is_none(), "{route}");
                    prop_assert!(route.get("regressions").is_none(), "{route}");
                    continue;
                };
                prop_assert_eq!(&route["latency"]["status"], status_name(latency.kind()));
                let mut want = Vec::new();
                if judged.verdict.kind() == Kind::Regression {
                    want.push("http_5xx_rate");
                }
                if latency.kind() == Kind::Regression {
                    want.push("p95_latency");
                }
                prop_assert_eq!(&route["regressions"], &Value::from(want));
            }
        }

        #[test]
        fn every_verdict_report_matches_the_schema_and_the_exit_code_table(
            verdict in verdict(),
            baseline in tally(),
            candidate in tally(),
            failures in failures(),
            expected in 1u64..,
            allowance in allowances::valid(),
        ) {
            prop_assume!(baseline.revision != candidate.revision);
            let want_status = match verdict {
                Verdict::Pass { .. } => "pass",
                Verdict::Regression { .. } => "regression",
                Verdict::Inconclusive { .. } => "inconclusive",
            };
            let report = super::verdict(
                &verdict,
                &baseline,
                &candidate,
                &evidence(failures),
                NonZeroU64::new(expected).unwrap(),
                allowances::text(allowance).parse().unwrap(),
            );
            check(&report, want_status)?;
            let output = serde_json::to_value(&report.output).unwrap();
            prop_assert_eq!(&output["expected_per_revision"], &Value::from(expected));
            let max_delta_pp = allowances::text(allowance).parse::<f64>().unwrap();
            prop_assert_eq!(&output["max_delta_pp"], &Value::from(max_delta_pp));
            prop_assert_eq!(&output["baseline"]["observed"], &Value::from(baseline.observed));
            prop_assert_eq!(&output["candidate"]["http_5xx"], &Value::from(candidate.http_5xx));
            match verdict {
                Verdict::Pass { delta_pp, resolution } | Verdict::Regression { delta_pp, resolution } => {
                    prop_assert_eq!(&output["delta_pp"], &Value::from(delta_pp));
                    prop_assert_eq!(&output["resolution_pp"], &Value::from(resolution.per_failure_pp));
                    let (low, high) = resolution.interval_pp;
                    prop_assert_eq!(&output["interval_pp"], &serde_json::json!({"low": low, "high": high}));
                    let warnings: Vec<&str> = resolution.warnings.iter().map(|w| warning_name(*w)).collect();
                    prop_assert_eq!(&output["warnings"], &serde_json::json!(warnings));
                }
                Verdict::Inconclusive { .. } => {
                    prop_assert_eq!(&output["reason"], "insufficient_spans");
                    for field in ["resolution_pp", "interval_pp", "warnings"] {
                        prop_assert!(output.get(field).is_none(), "{output}");
                    }
                }
            }
        }

        #[test]
        fn the_warnings_never_change_the_status_or_the_exit_code(
            verdict in verdict(),
            other in proptest::sample::subsequence(
                vec![Warning::AllowanceBelowResolution, Warning::AllowanceWithinChance],
                0..=2,
            ),
            baseline in tally(),
            candidate in tally(),
            failures in failures(),
            expected in 1u64..,
            allowance in allowances::valid(),
        ) {
            prop_assume!(baseline.revision != candidate.revision);
            let rewarned = match verdict.clone() {
                Verdict::Pass { delta_pp, mut resolution } => {
                    resolution.warnings = other;
                    Verdict::Pass { delta_pp, resolution }
                }
                Verdict::Regression { delta_pp, mut resolution } => {
                    resolution.warnings = other;
                    Verdict::Regression { delta_pp, resolution }
                }
                inconclusive @ Verdict::Inconclusive { .. } => inconclusive,
            };
            let evidence = evidence(failures);
            let expected = NonZeroU64::new(expected).unwrap();
            let allowance: MaxDeltaPp = allowances::text(allowance).parse().unwrap();
            let report = |v: &Verdict| super::verdict(v, &baseline, &candidate, &evidence, expected, allowance);
            let (before, after) = (report(&verdict), report(&rewarned));
            prop_assert_eq!(before.status, after.status);
            prop_assert_eq!(before.status.exit_code(), after.status.exit_code());
            let without_warnings = |r: &Report| {
                let mut output = serde_json::to_value(&r.output).unwrap();
                output.as_object_mut().unwrap().remove("warnings");
                output
            };
            prop_assert_eq!(without_warnings(&before), without_warnings(&after));
        }

        #[test]
        fn every_revisions_report_matches_its_schema_and_keeps_each_summary_in_order(
            summaries in summaries(),
        ) {
            let report = revisions(&summaries);
            let output = serde_json::to_value(&report.output).unwrap();
            let errors: Vec<String> = revisions_validator().iter_errors(&output).map(|e| e.to_string()).collect();
            prop_assert!(errors.is_empty(), "{output}: {errors:?}");
            prop_assert_eq!(report.status, Status::Ok);
            prop_assert_eq!(Some(report.status.exit_code()), table_exit_code("ok"));
            let expected: Vec<Value> = summaries
                .iter()
                .map(|s| serde_json::json!({
                    "revision": s.tally.revision.as_str(),
                    "observed": s.tally.observed,
                    "http_5xx": s.tally.http_5xx,
                    "first_seen": s.first_seen.to_string(),
                    "last_seen": s.last_seen.to_string(),
                }))
                .collect();
            prop_assert_eq!(
                output,
                serde_json::json!({ "schema_version": 1, "status": "ok", "revisions": expected })
            );
        }

        #[test]
        fn every_cluster_revisions_report_matches_its_schema_and_keeps_each_revision_in_order(
            view in cluster_view(),
        ) {
            let report = cluster_revisions(&view);
            let output = serde_json::to_value(&report.output).unwrap();
            let errors: Vec<String> = revisions_validator().iter_errors(&output).map(|e| e.to_string()).collect();
            prop_assert!(errors.is_empty(), "{output}: {errors:?}");
            prop_assert_eq!(report.status, Status::Ok);
            prop_assert_eq!(Some(report.status.exit_code()), table_exit_code("ok"));
            let revisions: Vec<Value> = view
                .revisions
                .iter()
                .map(|r| serde_json::json!({
                    "revision": r.summary.tally.revision.as_str(),
                    "observed": r.summary.tally.observed,
                    "http_5xx": r.summary.tally.http_5xx,
                    "first_seen": r.summary.first_seen.to_string(),
                    "last_seen": r.summary.last_seen.to_string(),
                    "replica_set": r.replica_set.as_ref().map(replica_set_json),
                }))
                .collect();
            let without_spans: Vec<Value> = view
                .without_spans
                .iter()
                .map(|r| serde_json::json!({
                    "revision": r.revision.as_str(),
                    "replica_set": replica_set_json(&r.replica_set),
                }))
                .collect();
            prop_assert_eq!(
                output,
                serde_json::json!({
                    "schema_version": 1,
                    "status": "ok",
                    "revisions": revisions,
                    "without_spans": without_spans,
                })
            );
        }

        #[test]
        fn every_cluster_failure_matches_the_revisions_schema_and_keeps_the_error(error in any::<String>()) {
            let report = cluster_failed(&error);
            let output = serde_json::to_value(&report.output).unwrap();
            let errors: Vec<String> = revisions_validator().iter_errors(&output).map(|e| e.to_string()).collect();
            prop_assert!(errors.is_empty(), "{output}: {errors:?}");
            prop_assert_eq!(&output["status"], "cluster_failed");
            prop_assert_eq!(serde_json::to_value(report.status).unwrap(), Value::from("cluster_failed"));
            prop_assert_eq!(Some(report.status.exit_code()), table_exit_code("cluster_failed"));
            prop_assert_eq!(&output["error"], &Value::from(error));
        }

        #[test]
        fn every_doctor_report_matches_its_schema_and_keeps_each_check_in_order(
            diagnosis in diagnosis(),
            names in attribute_names(),
        ) {
            let report = doctor(&diagnosis, &names);
            let output = serde_json::to_value(&report.output).unwrap();
            let errors: Vec<String> = doctor_validator().iter_errors(&output).map(|e| e.to_string()).collect();
            prop_assert!(errors.is_empty(), "{output}: {errors:?}");
            let want_status = if diagnosis.is_ok() { "ok" } else { "checks_failed" };
            prop_assert_eq!(&output["status"], want_status);
            prop_assert_eq!(serde_json::to_value(report.status).unwrap(), Value::from(want_status));
            prop_assert_eq!(Some(report.status.exit_code()), table_exit_code(want_status));
            let outcome = |ok: bool| if ok { "ok" } else { "failed" };
            let mut checks = vec![serde_json::json!({
                "name": "spans_found",
                "result": outcome(diagnosis.spans > 0),
                "spans": diagnosis.spans,
            })];
            checks.extend(diagnosis.checks.iter().map(|c| {
                let name = CHECK_NAMES.iter().find(|(check, _)| *check == c.check).unwrap().1;
                let mut check = serde_json::json!({
                    "name": name,
                    "result": outcome(c.is_ok()),
                    "failing": c.failing,
                    "trace_ids": c.examples.iter().map(|t| t.as_str()).collect::<Vec<_>>(),
                });
                let attribute = match c.check {
                    Check::RevisionHash => Some(&names.revision),
                    Check::RunId => Some(&names.run_id),
                    Check::StatusCode => Some(&names.status),
                    Check::SpanName => None,
                };
                if let Some(attribute) = attribute {
                    check["attribute"] = Value::from(attribute.as_str());
                }
                check
            }));
            prop_assert_eq!(
                output,
                serde_json::json!({
                    "schema_version": 1,
                    "status": want_status,
                    "truncated": diagnosis.truncated,
                    "checks": checks,
                })
            );
        }

        #[test]
        fn every_query_failure_report_matches_the_schema_and_keeps_the_error(error in any::<String>()) {
            let report = query_failed(&error);
            check(&report, "query_failed")?;
            let output = serde_json::to_value(&report.output).unwrap();
            prop_assert!(revisions_validator().is_valid(&output), "{}", output);
            prop_assert!(doctor_validator().is_valid(&output), "{}", output);
            prop_assert_eq!(&serde_json::to_value(&report.output).unwrap()["error"], &Value::from(error));
        }
    }

    #[test]
    fn the_revisions_schema_rejects_a_report_that_mixes_the_two_modes() {
        let entry = serde_json::json!({
            "revision": "64b8d95f77",
            "observed": 1,
            "http_5xx": 0,
            "first_seen": "2026-11-29T02:54:07.224467000Z",
            "last_seen": "2026-11-29T02:54:07.224467000Z",
        });
        let mut with_replica_set = entry.clone();
        with_replica_set["replica_set"] =
            serde_json::json!({"revision": 1, "replicas": 1, "ready_replicas": 1});
        let traces_only =
            serde_json::json!({"schema_version": 1, "status": "ok", "revisions": [entry]});
        let cluster = serde_json::json!({
            "schema_version": 1, "status": "ok", "revisions": [with_replica_set], "without_spans": [],
        });
        assert!(revisions_validator().is_valid(&traces_only));
        assert!(revisions_validator().is_valid(&cluster));
        let mut missing_list = cluster.clone();
        missing_list
            .as_object_mut()
            .unwrap()
            .remove("without_spans");
        let mut missing_replica_set = traces_only.clone();
        missing_replica_set["without_spans"] = serde_json::json!([]);
        let mut zero_revision = cluster.clone();
        zero_revision["revisions"][0]["replica_set"]["revision"] = serde_json::json!(0);
        let mut extra_in_cluster = cluster.clone();
        extra_in_cluster["revisions"][0]["ready"] = serde_json::json!(true);
        let mut extra_in_traces = traces_only.clone();
        extra_in_traces["revisions"][0]["ready"] = serde_json::json!(true);
        for output in [
            missing_list,
            missing_replica_set,
            zero_revision,
            extra_in_cluster,
            extra_in_traces,
        ] {
            assert!(!revisions_validator().is_valid(&output), "{output}");
        }
    }

    #[test]
    fn every_status_has_one_row_in_the_exit_code_table() {
        for status in Status::COMPARE
            .into_iter()
            .chain(Status::REVISIONS)
            .chain(Status::DOCTOR)
            .chain(Status::TRACE)
            .chain(Status::SEND)
        {
            let name = serde_json::to_value(status).unwrap();
            assert_eq!(
                table_exit_code(name.as_str().unwrap()),
                Some(status.exit_code()),
                "{name}"
            );
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod trace_properties {
    use proptest::prelude::*;
    use proptest::test_runner::Config;
    use serde_json::{Value, json};

    use super::*;
    use crate::domain::TraceId;
    use crate::trace::spans::{span, trace_spans};
    use crate::trace::{Exception, TraceSpan};

    fn config() -> Config {
        Config {
            failure_persistence: None,
            ..Config::default()
        }
    }

    fn validate(output: &Value) -> Vec<String> {
        jsonschema::validator_for(&serde_json::from_str(TRACE_SCHEMA).unwrap())
            .unwrap()
            .iter_errors(output)
            .map(|e| e.to_string())
            .collect()
    }

    fn expected_span(span: &TraceSpan) -> Value {
        json!({
            "span_id": span.span_id.as_str(),
            "parent_span_id": span.parent_span_id.as_ref().map(|id| id.as_str()),
            "name": span.name,
            "kind": match span.kind {
                SpanKind::Unspecified => "unspecified",
                SpanKind::Internal => "internal",
                SpanKind::Server => "server",
                SpanKind::Client => "client",
                SpanKind::Producer => "producer",
                SpanKind::Consumer => "consumer",
            },
            "service": span.service,
            "start_time": span.start_time.to_string(),
            "duration_ns": span.duration_ns,
            "status_code": match span.status {
                SpanStatus::Unset => "unset",
                SpanStatus::Ok => "ok",
                SpanStatus::Error => "error",
            },
            "status_message": span.status_message,
            "http_status": span.http_status.map(|s| s.code()),
            "revision": span.revision.as_ref().map(|r| r.as_str()),
            "exceptions": span.exceptions.iter().map(|e| json!({"type": e.type_name, "message": e.message})).collect::<Vec<_>>(),
        })
    }

    fn trace_id() -> TraceId {
        "0123456789abcdef0123456789abcdef".parse().unwrap()
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn every_trace_report_matches_its_schema_and_keeps_each_span_of_the_view(
            spans in prop_oneof![1 => Just(Vec::new()), 9 => trace_spans(80)],
        ) {
            let view = TraceView::from_spans(trace_id(), spans);
            let report = trace(&view);
            let output = serde_json::to_value(&report.output).unwrap();
            let errors = validate(&output);
            prop_assert!(errors.is_empty(), "{output}: {errors:?}");
            if view.spans.is_empty() {
                prop_assert_eq!(report.status, Status::NotFound);
                prop_assert_eq!(report.status.exit_code(), 6);
                prop_assert_eq!(output, json!({
                    "schema_version": 1,
                    "status": "not_found",
                    "trace_id": "0123456789abcdef0123456789abcdef",
                }));
            } else {
                prop_assert_eq!(report.status, Status::Ok);
                prop_assert_eq!(report.status.exit_code(), 0);
                prop_assert_eq!(output, json!({
                    "schema_version": 1,
                    "status": "ok",
                    "trace_id": "0123456789abcdef0123456789abcdef",
                    "span_count": view.span_count,
                    "truncated": view.truncated,
                    "spans": view.spans.iter().map(expected_span).collect::<Vec<_>>(),
                }));
            }
        }

        #[test]
        fn a_trace_query_failure_matches_the_trace_schema(error in any::<String>()) {
            let output = serde_json::to_value(&query_failed(&error).output).unwrap();
            let errors = validate(&output);
            prop_assert!(errors.is_empty(), "{output}: {errors:?}");
        }
    }

    #[test]
    fn the_trace_schema_rejects_a_span_that_breaks_its_bounds() {
        let mut hostile = span(1, 0);
        hostile.exceptions = vec![
            Exception {
                type_name: None,
                message: None,
            };
            5
        ];
        let view = TraceView {
            trace_id: trace_id(),
            span_count: 1,
            truncated: false,
            spans: vec![hostile],
        };
        let output = serde_json::to_value(&trace(&view).output).unwrap();
        assert!(!validate(&output).is_empty(), "{output}");
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod send_properties {
    use proptest::prelude::*;
    use proptest::test_runner::Config;
    use serde_json::{Value, json};

    use super::*;
    use crate::domain::{HttpStatus, TraceId};
    use crate::send::{Answer, Outcome};

    fn config() -> Config {
        Config {
            failure_persistence: None,
            ..Config::default()
        }
    }

    fn validate(output: &Value) -> Vec<String> {
        jsonschema::validator_for(&serde_json::from_str(SEND_SCHEMA).unwrap())
            .unwrap()
            .iter_errors(output)
            .map(|e| e.to_string())
            .collect()
    }

    fn run_id() -> RunId {
        "run-1".parse().unwrap()
    }

    fn answer(trace: u128, status: u16, revision: Option<&str>) -> Outcome {
        Outcome::Answered(Answer {
            trace_id: TraceId::from(trace),
            status: HttpStatus::try_from(status).unwrap(),
            revision: revision.map(|r| r.parse().unwrap()),
        })
    }

    fn outcomes() -> impl Strategy<Value = Vec<Outcome>> {
        let outcome = prop_oneof![
            6 => (any::<u128>(), 100u16..600, proptest::option::of(0usize..20)).prop_map(
                |(trace, status, revision)| Outcome::Answered(Answer {
                    trace_id: TraceId::from(trace),
                    status: HttpStatus::try_from(status).unwrap(),
                    revision: revision.map(|r| format!("rev-{r}").parse().unwrap()),
                })
            ),
            1 => any::<String>().prop_map(Outcome::Unanswered),
        ];
        proptest::collection::vec(outcome, 0..80)
    }

    #[test]
    fn a_run_with_a_response_to_every_request_is_ok_with_the_tally_of_each_revision() {
        let tally = SendTally::of(
            3,
            &[
                answer(2, 500, Some("aaaaaaaaaa")),
                answer(1, 200, Some("aaaaaaaaaa")),
                answer(3, 302, None),
            ],
        );
        let report = send(&run_id(), &tally);
        let output = serde_json::to_value(&report.output).unwrap();
        assert_eq!(report.status, Status::Ok);
        assert_eq!(report.status.exit_code(), 0);
        assert_eq!(
            output,
            json!({
                "schema_version": 1,
                "status": "ok",
                "run_id": "run-1",
                "requested": 3,
                "sent": 3,
                "answered": 3,
                "truncated": false,
                "revisions": [
                    {
                        "revision": "aaaaaaaaaa",
                        "answered": 2,
                        "statuses": {"200": 1, "500": 1},
                        "evidence": [{"trace_id": "00000000000000000000000000000002", "http_status": 500}],
                    },
                    {"revision": null, "answered": 1, "statuses": {"302": 1}, "evidence": []},
                ],
            })
        );
        assert!(validate(&output).is_empty(), "{output}");
    }

    #[test]
    fn a_run_with_an_unanswered_request_is_incomplete_with_the_first_error() {
        let tally = SendTally::of(
            3,
            &[
                answer(1, 200, None),
                Outcome::Unanswered("io: connection refused".to_owned()),
                Outcome::Unanswered("timeout: global".to_owned()),
            ],
        );
        let report = send(&run_id(), &tally);
        let output = serde_json::to_value(&report.output).unwrap();
        assert_eq!(report.status, Status::Incomplete);
        assert_eq!(report.status.exit_code(), 8);
        assert_eq!(output["status"], "incomplete");
        assert_eq!(output["error"], "io: connection refused");
        assert_eq!(output["answered"], 1);
        assert!(validate(&output).is_empty(), "{output}");
    }

    #[test]
    fn a_run_that_ran_out_of_time_before_sending_every_request_says_how_many_it_sent() {
        let tally = SendTally::of(5, &[answer(1, 200, None), answer(2, 200, None)]);
        let report = send(&run_id(), &tally);
        let output = serde_json::to_value(&report.output).unwrap();
        assert_eq!(report.status, Status::Incomplete);
        assert_eq!(
            output["error"],
            "the timeout ran out after sending 2 of 5 requests"
        );
        assert!(validate(&output).is_empty(), "{output}");
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn every_send_report_matches_its_schema_and_keeps_the_tally(
            outcomes in outcomes(),
            extra in 0u64..3,
        ) {
            let requested = outcomes.len() as u64 + extra;
            prop_assume!(requested >= 1);
            let tally = SendTally::of(requested, &outcomes);
            let report = send(&run_id(), &tally);
            let output = serde_json::to_value(&report.output).unwrap();
            let errors = validate(&output);
            prop_assert!(errors.is_empty(), "{output}: {errors:?}");
            let want = if tally.is_complete() { Status::Ok } else { Status::Incomplete };
            prop_assert_eq!(report.status, want);
            prop_assert_eq!(&output["status"], &serde_json::to_value(want).unwrap());
            prop_assert_eq!(output["requested"].as_u64(), Some(tally.requested));
            prop_assert_eq!(output["sent"].as_u64(), Some(tally.sent));
            prop_assert_eq!(output["answered"].as_u64(), Some(tally.answered));
            prop_assert_eq!(output["truncated"].as_bool(), Some(tally.truncated));
            let revisions = output["revisions"].as_array().unwrap();
            prop_assert_eq!(revisions.len(), tally.revisions.len());
            for (entry, want) in revisions.iter().zip(&tally.revisions) {
                let name = want.revision.as_ref().map(ToString::to_string);
                prop_assert_eq!(&entry["revision"], &json!(name));
                prop_assert_eq!(entry["answered"].as_u64(), Some(want.answered));
                let statuses: BTreeMap<String, u64> = want.statuses.iter().map(|(k, v)| (k.to_string(), *v)).collect();
                prop_assert_eq!(&entry["statuses"], &json!(statuses));
                let evidence: Vec<Value> = want.evidence.iter().map(|e| json!({"trace_id": e.trace_id.as_str(), "http_status": e.http_status.code()})).collect();
                prop_assert_eq!(&entry["evidence"], &json!(evidence));
            }
            if tally.is_complete() {
                prop_assert!(output.get("error").is_none());
            } else {
                let error = output["error"].as_str().unwrap();
                match &tally.first_error {
                    Some(first) => prop_assert_eq!(error, first.as_str()),
                    None => prop_assert_eq!(error, format!("the timeout ran out after sending {} of {} requests", tally.sent, tally.requested)),
                }
            }
        }
    }

    #[test]
    fn the_send_schema_rejects_a_status_outside_its_bounds() {
        let tally = SendTally::of(1, &[answer(1, 200, Some("aaaaaaaaaa"))]);
        let mut output = serde_json::to_value(&send(&run_id(), &tally).output).unwrap();
        output["revisions"][0]["statuses"] = json!({"600": 1});
        assert!(!validate(&output).is_empty(), "{output}");
        output["revisions"][0]["statuses"] = json!({"200": 1});
        output["error"] = json!("extra");
        assert!(!validate(&output).is_empty(), "{output}");
    }
}
