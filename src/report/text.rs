//! The text of a report for a person at a terminal.
//!
//! It draws the same `Output` that becomes the JSON object, so it shows no value that the JSON
//! lacks, and it ends with the commands to run next, filled with the arguments of this run.
//! Every piece of text passes `trace::clean` on its way out, so no control character,
//! bidirectional formatting character, or line separator of a value reaches the terminal. The
//! only escape sequences in the text are the colors that this module writes.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use super::{
    CheckOutcome, CheckOutput, ClusterRevisionsOutput, ClusterSidesOutput, CompareOutput,
    DoctorOutput, EvidenceOutput, FailureOutput, GateActionOutput, GateOutput, LatencyChecks,
    LiveOutput, NotFoundOutput, Output, RateSource, RegressionOutput, ReplicaSetOutput, Report,
    ResolutionOutput, RevisionOutput, RevisionsOutput, RouteOutput, RoutesOutput, SendOutput,
    SpanOutput, Status, TallyOutput, TraceOutput, WarningOutput,
};
use crate::domain::{DeploymentName, Namespace, Route, RunId};
use crate::trace::clean;

/// A flag of the trace store that this run took from the command line. `value` is `None`
/// when revgate does not repeat the value, because it can carry a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreFlag {
    pub flag: &'static str,
    pub value: Option<String>,
}

/// The arguments of this run that a next command repeats. It holds only values given on the
/// command line: a value from the environment reaches the next command from the environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rerun {
    pub store: Vec<StoreFlag>,
    pub namespace: Option<Namespace>,
    pub deployment: Option<DeploymentName>,
    pub run_id: Option<RunId>,
    pub route: Option<Route>,
}

/// Draws a report as lines of text without a final line break. With `color`, the status
/// and the result of each check carry an ANSI color as well as their word.
pub fn render(report: &Report, rerun: &Rerun, color: bool) -> String {
    let mut page = Page::default();
    match &report.output {
        Output::Compare(output) => compare(&mut page, output),
        Output::Routes(output) => routes(&mut page, output),
        Output::Revisions(output) => revisions(&mut page, output),
        Output::ClusterRevisions(output) => cluster_revisions(&mut page, output),
        Output::Doctor(output) => doctor(&mut page, output),
        Output::Failure(output) => failure(&mut page, output),
        Output::Trace(output) => trace(&mut page, output),
        Output::NotFound(output) => not_found(&mut page, output),
        Output::Send(output) => send(&mut page, output),
    }
    let next = next(&report.output, rerun);
    if !next.is_empty() {
        page.blank();
        page.text("next");
        for command in &next {
            page.lines.extend(command.lines());
        }
    }
    page.finish(color)
}

/// Draws a report as Markdown for a CI summary or a pull request comment: the status word in
/// bold, then the text without color in a code fence. The fence is longer than every run of
/// backticks in the text, so no value closes it, and Markdown renders nothing inside it.
pub fn markdown(report: &Report, rerun: &Rerun) -> String {
    let text = render(report, rerun, false);
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!(
        "**{}**\n\n{fence}text\n{text}\n{fence}",
        status_word(report.status)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Good,
    Bad,
    Warn,
}

impl Tone {
    fn of(status: Status) -> Self {
        match status {
            Status::Ok | Status::Pass => Tone::Good,
            Status::Inconclusive | Status::Incomplete => Tone::Warn,
            Status::Regression
            | Status::QueryFailed
            | Status::ChecksFailed
            | Status::NotFound
            | Status::ClusterFailed => Tone::Bad,
        }
    }

    fn sgr(self) -> &'static str {
        match self {
            Tone::Good => "\u{1b}[1;32m",
            Tone::Bad => "\u{1b}[1;31m",
            Tone::Warn => "\u{1b}[1;33m",
        }
    }
}

const RESET: &str = "\u{1b}[0m";

struct Piece {
    text: String,
    tone: Option<Tone>,
}

fn plain(text: impl Into<String>) -> Piece {
    Piece {
        text: text.into(),
        tone: None,
    }
}

fn toned(tone: Tone, text: impl Into<String>) -> Piece {
    Piece {
        text: text.into(),
        tone: Some(tone),
    }
}

type Line = Vec<Piece>;

#[derive(Default)]
struct Page {
    lines: Vec<Line>,
}

impl Page {
    fn text(&mut self, text: impl Into<String>) {
        self.lines.push(vec![plain(text)]);
    }

    fn blank(&mut self) {
        self.lines.push(Vec::new());
    }

    fn headline(&mut self, status: Status, summary: &str) {
        let mut line = vec![toned(Tone::of(status), status_word(status))];
        if !summary.is_empty() {
            line.push(plain(format!("  {summary}")));
        }
        self.lines.push(line);
    }

    fn table(&mut self, indent: &str, rows: Vec<Vec<Cell>>) {
        self.lines.extend(layout(indent, rows));
    }

    fn finish(self, color: bool) -> String {
        let lines: Vec<String> = self
            .lines
            .iter()
            .map(|line| {
                let text: String = line
                    .iter()
                    .map(|piece| {
                        let text = clean(&piece.text);
                        match piece.tone {
                            Some(tone) if color => format!("{}{text}{RESET}", tone.sgr()),
                            _ => text,
                        }
                    })
                    .collect();
                text.trim_end_matches(' ').to_owned()
            })
            .collect();
        lines.join("\n")
    }
}

struct Cell {
    text: String,
    right: bool,
    tone: Option<Tone>,
}

fn left(text: impl Into<String>) -> Cell {
    Cell {
        text: text.into(),
        right: false,
        tone: None,
    }
}

fn right(text: impl Into<String>) -> Cell {
    Cell {
        text: text.into(),
        right: true,
        tone: None,
    }
}

fn tone_cell(tone: Tone, text: impl Into<String>) -> Cell {
    Cell {
        text: text.into(),
        right: false,
        tone: Some(tone),
    }
}

/// Lays rows out in columns two spaces apart, each as wide as its widest cell.
fn layout(indent: &str, rows: Vec<Vec<Cell>>) -> Vec<Line> {
    let mut widths: Vec<usize> = Vec::new();
    for row in &rows {
        for (column, cell) in row.iter().enumerate() {
            let width = cell.text.chars().count();
            match widths.get_mut(column) {
                Some(widest) => *widest = (*widest).max(width),
                None => widths.push(width),
            }
        }
    }
    rows.into_iter()
        .map(|row| {
            let mut line = vec![plain(indent)];
            for (column, cell) in row.into_iter().enumerate() {
                if column > 0 {
                    line.push(plain("  "));
                }
                let pad = widths
                    .get(column)
                    .map_or(0, |w| w.saturating_sub(cell.text.chars().count()));
                let spaces = " ".repeat(pad);
                if cell.right {
                    line.push(plain(spaces));
                    line.push(Piece {
                        text: cell.text,
                        tone: cell.tone,
                    });
                } else {
                    line.push(Piece {
                        text: cell.text,
                        tone: cell.tone,
                    });
                    line.push(plain(spaces));
                }
            }
            line
        })
        .collect()
}

fn status_word(status: Status) -> &'static str {
    match status {
        Status::Ok => "OK",
        Status::Pass => "PASS",
        Status::Regression => "REGRESSION",
        Status::Inconclusive => "INCONCLUSIVE",
        Status::QueryFailed => "QUERY FAILED",
        Status::ChecksFailed => "CHECKS FAILED",
        Status::NotFound => "NOT FOUND",
        Status::ClusterFailed => "CLUSTER FAILED",
        Status::Incomplete => "INCOMPLETE",
    }
}

fn count(n: impl std::fmt::Display, one: &str, many: &str) -> String {
    let n = n.to_string();
    if n == "1" {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// The 5xx rate in percent with two decimals, or `-` for a revision without spans.
fn rate(http_5xx: u64, observed: u64) -> String {
    if observed == 0 {
        "-".to_owned()
    } else {
        format!("{:.2}%", http_5xx as f64 * 100.0 / observed as f64)
    }
}

/// A number of percentage points with at most two decimals and no trailing zero.
fn points(value: f64) -> String {
    let fixed = format!("{value:.2}");
    let short = fixed.trim_end_matches('0').trim_end_matches('.');
    if short == "-0" {
        "0".to_owned()
    } else {
        short.to_owned()
    }
}

/// The difference with two decimals, or with every digit when two decimals would compare
/// with the allowance otherwise than the difference does, and a `+` when it is positive.
fn difference(delta: f64, allowed: f64) -> String {
    let short = points(delta);
    let keeps_order = short
        .parse::<f64>()
        .is_ok_and(|shown| shown.partial_cmp(&allowed) == delta.partial_cmp(&allowed));
    let shown = if keeps_order {
        short
    } else {
        format!("{delta}")
    };
    if delta > 0.0 {
        format!("+{shown}")
    } else {
        shown
    }
}

/// A positive number of points rounded to two significant digits, without trailing zeros.
fn step(value: f64) -> String {
    format!("{value:.1e}").parse().unwrap_or(value).to_string()
}

fn warning_text(warning: WarningOutput) -> &'static str {
    match warning {
        WarningOutput::AllowanceBelowResolution => {
            "the allowance is below the resolution: one failed request decides the verdict"
        }
        WarningOutput::AllowanceWithinChance => {
            "the allowance is inside the interval: chance alone can decide the verdict at these counts"
        }
        WarningOutput::FewSpansForP95 => {
            "fewer than 72 requests without a 5xx on a revision: its p95 may be below the true p95"
        }
    }
}

/// A duration in the largest unit below it: ns, µs, ms, or s.
fn duration(ns: u64) -> String {
    let n = ns as f64;
    if ns < 1_000 {
        format!("{ns} ns")
    } else if ns < 1_000_000 {
        format!("{:.1} µs", n / 1e3)
    } else if ns < 1_000_000_000 {
        format!("{:.1} ms", n / 1e6)
    } else {
        format!("{:.2} s", n / 1e9)
    }
}

fn tally_row(tally: &TallyOutput, role: &str) -> Vec<Cell> {
    vec![
        left(tally.revision.as_str()),
        right(tally.observed.to_string()),
        right(tally.http_5xx.to_string()),
        right(rate(tally.http_5xx, tally.observed)),
        left(role),
    ]
}

fn evidence_rows(evidence: &[EvidenceOutput]) -> Vec<Vec<Cell>> {
    evidence
        .iter()
        .map(|e| {
            vec![
                left(e.trace_id.as_str()),
                left(format!("HTTP {}", e.http_status)),
            ]
        })
        .collect()
}

/// What the text of one verdict shows: the verdict of a route, its counts, and the values
/// of the run.
struct Judged<'a> {
    deadline: Option<&'a super::DeadlineOutput>,
    coverage: Option<&'a super::CoverageOutput>,
    metrics_settled: Option<bool>,
    policy: Option<&'a super::PolicyOutput>,
    status: Status,
    expected_per_revision: u64,
    max_delta_pp: f64,
    baseline: &'a TallyOutput,
    candidate: &'a TallyOutput,
    delta_pp: Option<f64>,
    resolution: Option<&'a ResolutionOutput>,
    max_p95_increase_pct: Option<f64>,
    latency: Option<&'a LatencyChecks>,
    evidence: &'a [EvidenceOutput],
    cluster: Option<&'a ClusterSidesOutput>,
    gate: Option<&'a GateOutput>,
    counted: Counted,
    live: Option<&'a LiveOutput>,
}

/// What counted the requests of a `compare`, and the fact that the text shows for it.
#[derive(Clone, Copy)]
enum Counted {
    Spans,
    Requests { shown: bool },
}

impl Counted {
    fn of(rate_from: Option<RateSource>, shown: bool) -> Self {
        match rate_from {
            None => Self::Spans,
            Some(RateSource::Prometheus | RateSource::Clickhouse) => {
                Self::Requests { shown: false }
            }
            Some(RateSource::Metrics) => Self::Requests { shown },
        }
    }

    fn unit(self) -> &'static str {
        match self {
            Self::Spans => "spans",
            Self::Requests { .. } => "requests",
        }
    }

    fn fact(self) -> Option<Vec<Cell>> {
        match self {
            Self::Requests { shown: true } => Some(rate_from_fact()),
            _ => None,
        }
    }
}

fn window_fact(live: &LiveOutput) -> Vec<Cell> {
    vec![
        left("window"),
        left(format!("{} to {}", live.start, live.end)),
    ]
}

fn rate_from_fact() -> Vec<Cell> {
    vec![
        left("rate from"),
        left("HTTP request metrics, evidence from the spans"),
    ]
}

fn compare(page: &mut Page, output: &CompareOutput) {
    judged(
        page,
        &Judged {
            status: output.status,
            expected_per_revision: output.expected_per_revision,
            max_delta_pp: output.max_delta_pp,
            metrics_settled: output.metrics_settled,
            baseline: &output.baseline,
            candidate: &output.candidate,
            delta_pp: output.delta_pp,
            resolution: output.resolution.as_ref(),
            max_p95_increase_pct: output.max_p95_increase_pct,
            latency: output.latency.as_ref(),
            deadline: output.deadline.as_deref(),
            coverage: output.coverage.as_deref(),
            policy: output.policy.as_deref(),
            evidence: &output.evidence,
            cluster: output.cluster.as_deref(),
            gate: output.gate.as_deref(),
            counted: Counted::of(output.rate_from, true),
            live: output.live.as_ref(),
        },
    );
}

/// The facts of the Kubernetes mode: who chose the revisions, and the ReplicaSet of each side.
fn cluster_facts(cluster: &ClusterSidesOutput) -> Vec<Vec<Cell>> {
    let side = |role: &str, replica_set: Option<&ReplicaSetOutput>| match replica_set {
        Some(r) => format!(
            "{role} revision {}, {} of {} ready",
            r.revision, r.ready_replicas, r.replicas
        ),
        None => format!("{role} has no ReplicaSet"),
    };
    vec![
        vec![
            left("cluster"),
            left(if cluster.chose_revisions {
                "revisions of the rollout in progress"
            } else {
                "revisions given on the command line"
            }),
        ],
        vec![
            left("replica sets"),
            left(format!(
                "{}; {}",
                side("baseline", cluster.baseline.as_ref()),
                side("candidate", cluster.candidate.as_ref())
            )),
        ],
    ]
}

/// What `gate` did after the verdict, and the test requests it sent.
fn gate_fact(gate: &GateOutput) -> Vec<Cell> {
    let action = match (gate.action, gate.dry_run) {
        (GateActionOutput::None, _) => "left the rollout as it is",
        (GateActionOutput::Resume, true) => "would resume the rollout (dry run)",
        (GateActionOutput::Undo, true) => "would undo the rollout to the baseline (dry run)",
        (GateActionOutput::Resume, false) => "resumed the rollout",
        (GateActionOutput::Undo, false) => "undid the rollout to the baseline",
    };
    let requests = &gate.requests;
    vec![
        left("gate"),
        left(format!(
            "{action}; sent {} of {} requests, {} answered",
            requests.sent, requests.requested, requests.answered
        )),
    ]
}

/// A p95, or `none` when the revision has no span without a 5xx.
fn p95(ns: Option<u64>) -> String {
    ns.map_or_else(|| "none".to_owned(), duration)
}

/// The headline of a route whose latency was judged.
fn latency_summary(status: Status, checks: &LatencyChecks) -> String {
    match (status, checks.regressions.as_slice()) {
        (Status::Regression, [RegressionOutput::P95Latency]) => {
            "the p95 latency of the candidate rose by more than the allowance".to_owned()
        }
        (Status::Regression, [_, _]) => {
            "the 5xx rate and the p95 latency of the candidate rose by more than their allowances"
                .to_owned()
        }
        (Status::Regression, _) => {
            "the 5xx rate of the candidate rose by more than the allowance".to_owned()
        }
        (Status::Inconclusive, _) => {
            let missing: Vec<&str> = [
                ("baseline", checks.latency.baseline_p95_ns),
                ("candidate", checks.latency.candidate_p95_ns),
            ]
            .into_iter()
            .filter(|(_, p95)| p95.is_none())
            .map(|(role, _)| role)
            .collect();
            if let [one] = missing.as_slice() {
                format!("the {one} has no request without a 5xx, so it has no p95")
            } else {
                "neither revision has a request without a 5xx, so neither has a p95".to_owned()
            }
        }
        _ => "the 5xx rate and the p95 latency of the candidate stayed within their allowances"
            .to_owned(),
    }
}

fn judged(page: &mut Page, output: &Judged<'_>) {
    let summary = match (output.status, output.delta_pp, output.latency) {
        _ if output.metrics_settled == Some(false) => {
            "metrics did not reach the end of the window".to_owned()
        }
        _ if output.policy.is_some() || output.deadline.is_some() => "per-route checks".to_owned(),
        (status, _, Some(checks)) => latency_summary(status, checks),
        (Status::Regression, _, _) => {
            "the 5xx rate of the candidate rose by more than the allowance".to_owned()
        }
        (Status::Pass, Some(delta), _) if delta > 0.0 => {
            "the 5xx rate of the candidate rose within the allowance".to_owned()
        }
        (Status::Pass, _, _) => "the 5xx rate of the candidate did not rise".to_owned(),
        _ => {
            let short: Vec<String> = [
                ("baseline", output.baseline),
                ("candidate", output.candidate),
            ]
            .into_iter()
            .filter(|(_, tally)| tally.observed < output.expected_per_revision)
            .map(|(role, tally)| format!("the {role} has {}", tally.observed))
            .collect();
            format!(
                "fewer {} than expected: {} of {}",
                output.counted.unit(),
                short.join(" and "),
                output.expected_per_revision
            )
        }
    };
    page.headline(output.status, &summary);
    page.blank();
    page.table(
        "  ",
        vec![
            vec![
                left("revision"),
                right("requests"),
                right("5xx"),
                right("rate"),
                left(""),
            ],
            tally_row(output.baseline, "baseline"),
            tally_row(output.candidate, "candidate"),
        ],
    );
    page.blank();
    let mut facts = Vec::new();
    coverage_facts(&mut facts, output);
    policy_facts(&mut facts, output);
    comparison_facts(&mut facts, output);
    page.table("  ", facts);
    let warnings = output.resolution.iter().flat_map(|r| &r.warnings);
    for (index, warning) in warnings.enumerate() {
        if index == 0 {
            page.blank();
        }
        page.lines.push(vec![
            plain("  "),
            toned(Tone::Warn, "warning"),
            plain(format!("  {}", warning_text(*warning))),
        ]);
    }
    if !output.evidence.is_empty() {
        page.blank();
        page.text("  evidence");
        page.table("    ", evidence_rows(output.evidence));
    }
}

fn coverage_facts(facts: &mut Vec<Vec<Cell>>, output: &Judged<'_>) {
    if let Some(d) = output.deadline {
        facts.push(vec![
            left("deadline"),
            left(format!(
                "{}% within {} ms ({:?}), rate {:?}",
                d.min_within_pct, d.milliseconds, d.status, d.rate_status
            )),
        ]);
        for (side, s) in [("baseline", &d.baseline), ("candidate", &d.candidate)] {
            facts.push(vec![
                left(side),
                left(format!(
                    "{}/{} {}",
                    s.within.map_or_else(|| "-".into(), |n| n.to_string()),
                    s.total,
                    s.reason
                )),
            ]);
        }
    }
    if let Some(c) = output.coverage {
        facts.push(vec![
            left(if c.source == "clickhouse" {
                "ClickHouse"
            } else {
                "Prometheus"
            }),
            left(format!(
                "{} ({} baseline pods, {} candidate pods), traces not requested",
                c.reason, c.baseline_pods, c.candidate_pods
            )),
        ]);
    }
}
fn policy_facts(facts: &mut Vec<Vec<Cell>>, output: &Judged<'_>) {
    if let Some(p) = output.policy {
        for check in &p.percentiles {
            let mode = if check.required {
                "required"
            } else {
                "report only"
            };
            let duration = |value: Option<u64>, bounds: Option<[u64; 2]>| {
                if let Some([lo, hi]) = bounds {
                    format!("[{lo}, {hi}] ms")
                } else {
                    value.map_or_else(|| "unknown".to_owned(), |v| format!("{v} ns"))
                }
            };
            let change = check
                .increase_pct
                .map_or_else(|| "undefined".to_owned(), |v| format!("{v:+.3}%"));
            let change = if let Some([a, b]) = check.increase_bounds_pct {
                let pct = |v: Option<f64>| {
                    v.map_or_else(|| "undefined".to_owned(), |x| format!("{x:+.3}%"))
                };
                format!("{} to {}", pct(a), pct(b))
            } else {
                change
            };
            facts.push(vec![
                left(format!("p{} {mode}", check.percentile)),
                left(format!(
                    "{:?} {} to {} ({change}, limit {}%, n={}/{}, {})",
                    check.status,
                    duration(check.baseline_ns, check.baseline_bounds_ms),
                    duration(check.candidate_ns, check.candidate_bounds_ms),
                    check.max_increase_pct,
                    check.baseline_count,
                    check.candidate_count,
                    check.reason
                )),
            ]);
        }
        if p.probes_complete == Some(false) {
            facts.push(vec![
                left("probes"),
                left("probe replies and observed spans do not match"),
            ]);
        }
        facts.push(vec![left("relative"), left(format!("{:?}", p.relative))]);
        if let Some(c) = &p.confidence {
            facts.push(vec![
                left("confidence"),
                left(format!("{} {}", c.reason, c.method)),
            ]);
            if let Some(upper) = c.delta_upper_pp {
                facts.push(vec![left("delta upper"), left(format!("{upper} pp"))]);
            }
            for (side, bound) in [
                ("baseline upper", c.baseline_upper_pct),
                ("candidate upper", c.candidate_upper_pct),
            ] {
                if let Some(x) = bound {
                    facts.push(vec![left(side), left(format!("{x}%"))]);
                }
            }
        }
        if let Some(limit) = p.ceiling_pct {
            facts.push(vec![
                left("5xx ceiling"),
                left(format!(
                    "{limit}% baseline {} candidate {}",
                    p.baseline, p.candidate
                )),
            ]);
        }
    }
}
fn comparison_facts(facts: &mut Vec<Vec<Cell>>, output: &Judged<'_>) {
    if let Some(delta) = output.delta_pp {
        facts.push(vec![
            left("difference"),
            left(format!("{} pp", difference(delta, output.max_delta_pp))),
        ]);
    }
    facts.push(vec![
        left("allowed"),
        left(format!("{} pp", output.max_delta_pp)),
    ]);
    if let Some(resolution) = output.resolution {
        let allowed = output.max_delta_pp;
        facts.push(vec![
            left("resolution"),
            left(format!(
                "{} pp per failed request",
                step(resolution.resolution_pp)
            )),
        ]);
        facts.push(vec![
            left("interval"),
            left(format!(
                "{} to {} pp (95%)",
                difference(resolution.interval_pp.low, allowed),
                difference(resolution.interval_pp.high, allowed)
            )),
        ]);
    }
    if let (Some(checks), Some(limit)) = (output.latency, output.max_p95_increase_pct) {
        let latency = &checks.latency;
        let mut shown = format!(
            "{} to {}",
            p95(latency.baseline_p95_ns),
            p95(latency.candidate_p95_ns)
        );
        if let Some(increase) = latency.increase_pct {
            shown.push_str(&format!(" ({}%)", difference(increase, limit)));
        }
        facts.push(vec![left("p95"), left(shown)]);
        facts.push(vec![left("p95 allowed"), left(format!("+{limit}%"))]);
    }
    facts.push(vec![
        left("expected"),
        left(format!(
            "{} {} per revision",
            output.expected_per_revision,
            output.counted.unit()
        )),
    ]);
    facts.extend(output.counted.fact());
    facts.extend(output.live.map(window_fact));
    if let Some(cluster) = output.cluster {
        facts.extend(cluster_facts(cluster));
    }
    if let Some(gate) = output.gate {
        facts.push(gate_fact(gate));
    }
}

/// The routes from the worst verdict to the best, in the order given within one kind.
fn worst_first(output: &RoutesOutput) -> Vec<&RouteOutput> {
    let mut order: Vec<&RouteOutput> = output.routes.iter().collect();
    order.sort_by_key(|route| Reverse(route.kind));
    order
}

fn route_summary(output: &RoutesOutput) -> String {
    let total = output.routes.len();
    let worst = output
        .routes
        .iter()
        .filter(|route| route.status == output.status)
        .count();
    let judged_latency = output.max_p95_increase_pct.is_some();
    let unit = Counted::of(output.rate_from, false).unit();
    match (output.status, judged_latency) {
        _ if output
            .routes
            .iter()
            .any(|r| r.metrics_settled == Some(false)) =>
        {
            "some metric windows are incomplete".to_owned()
        }
        _ if output
            .routes
            .iter()
            .any(|r| r.policy.is_some() || r.deadline.is_some()) =>
        {
            format!("combined checks across {total} routes")
        }
        (Status::Regression, false) => format!(
            "the 5xx rate of the candidate rose by more than the allowance on {worst} of {total} routes"
        ),
        (Status::Regression, true) => format!(
            "a check of the candidate rose by more than its allowance on {worst} of {total} routes"
        ),
        (Status::Inconclusive, false) => {
            format!("fewer {unit} than expected on {worst} of {total} routes")
        }
        (Status::Inconclusive, true) => {
            format!("fewer {unit} than expected or no p95 on {worst} of {total} routes")
        }
        (_, false) => format!(
            "the 5xx rate of the candidate stayed within the allowance on all {total} routes"
        ),
        (_, true) => format!(
            "the 5xx rate and the p95 latency of the candidate stayed within their allowances on all {total} routes"
        ),
    }
}
/// The headline with the worst status, a table of the status of each route, worst first,
/// and the text of each route as `compare` draws one route, under its name.
fn routes(page: &mut Page, output: &RoutesOutput) {
    let judged_latency = output.max_p95_increase_pct.is_some();
    let summary = route_summary(output);
    page.headline(output.status, &summary);
    page.blank();
    let order = worst_first(output);
    let mut header = vec![left("status"), left("difference")];
    if judged_latency {
        header.push(left("p95"));
    }
    header.push(left("route"));
    let mut rows = vec![header];
    rows.extend(order.iter().map(|route| {
        let mut row = vec![
            tone_cell(Tone::of(route.status), status_word(route.status)),
            left(route.delta_pp.map_or_else(
                || "-".to_owned(),
                |delta| format!("{} pp", difference(delta, output.max_delta_pp)),
            )),
        ];
        if let Some(limit) = output.max_p95_increase_pct {
            let increase = route
                .latency
                .as_ref()
                .and_then(|checks| checks.latency.increase_pct);
            row.push(left(increase.map_or_else(
                || "-".to_owned(),
                |increase| format!("{}%", difference(increase, limit)),
            )));
        }
        row.push(left(route.route.as_str()));
        row
    }));
    page.table("  ", rows);
    let mut facts = output
        .cluster
        .as_ref()
        .map(cluster_facts)
        .unwrap_or_default();
    if output.rate_from == Some(RateSource::Metrics) {
        facts.push(rate_from_fact());
    }
    facts.extend(output.live.as_ref().map(window_fact));
    facts.extend(output.gate.as_deref().map(gate_fact));
    if !facts.is_empty() {
        page.blank();
        page.table("  ", facts);
    }
    for route in order {
        page.blank();
        page.text(format!("route  {}", route.route));
        let mut block = Page::default();
        judged(
            &mut block,
            &Judged {
                status: route.status,
                expected_per_revision: output.expected_per_revision,
                max_delta_pp: output.max_delta_pp,
                metrics_settled: route.metrics_settled,
                baseline: &route.baseline,
                candidate: &route.candidate,
                delta_pp: route.delta_pp,
                resolution: route.resolution.as_ref(),
                max_p95_increase_pct: output.max_p95_increase_pct,
                latency: route.latency.as_ref(),
                deadline: route.deadline.as_deref(),
                coverage: route.coverage.as_deref(),
                policy: route.policy.as_deref(),
                evidence: &route.evidence,
                cluster: None,
                gate: None,
                counted: Counted::of(output.rate_from, false),
                live: None,
            },
        );
        page.lines.extend(block.lines.into_iter().map(|line| {
            if line.is_empty() {
                line
            } else {
                std::iter::once(plain("  ")).chain(line).collect()
            }
        }));
    }
}

fn revision_cells(revision: &RevisionOutput) -> Vec<Cell> {
    vec![
        left(revision.revision.as_str()),
        right(revision.observed.to_string()),
        right(revision.http_5xx.to_string()),
        right(rate(revision.http_5xx, revision.observed)),
        left(revision.first_seen.as_str()),
        left(revision.last_seen.as_str()),
    ]
}

fn revision_header() -> Vec<Cell> {
    vec![
        left("revision"),
        right("requests"),
        right("5xx"),
        right("rate"),
        left("first seen"),
        left("last seen"),
    ]
}

fn revisions_headline(page: &mut Page, status: Status, served: usize) {
    let summary = match served {
        0 => "no revision served a matching span".to_owned(),
        n => format!(
            "{} served spans, oldest first",
            count(n, "revision", "revisions")
        ),
    };
    page.headline(status, &summary);
}

fn revisions(page: &mut Page, output: &RevisionsOutput) {
    revisions_headline(page, output.status, output.revisions.len());
    if output.revisions.is_empty() {
        return;
    }
    page.blank();
    let rows = std::iter::once(revision_header())
        .chain(output.revisions.iter().map(revision_cells))
        .collect();
    page.table("  ", rows);
}

fn cluster_revisions(page: &mut Page, output: &ClusterRevisionsOutput) {
    revisions_headline(page, output.status, output.revisions.len());
    if !output.revisions.is_empty() {
        page.blank();
        let mut header = revision_header();
        header.extend([right("replica set"), right("ready")]);
        let rows = std::iter::once(header)
            .chain(output.revisions.iter().map(|r| {
                let mut cells = revision_cells(&r.spans);
                match &r.replica_set {
                    Some(set) => cells.extend([
                        right(set.revision.to_string()),
                        right(format!("{}/{}", set.ready_replicas, set.replicas)),
                    ]),
                    None => cells.extend([right("gone"), right("")]),
                }
                cells
            }))
            .collect();
        page.table("  ", rows);
    }
    if !output.without_spans.is_empty() {
        page.blank();
        page.text("  without spans");
        let rows = std::iter::once(vec![left("revision"), right("replica set"), right("ready")])
            .chain(output.without_spans.iter().map(|r| {
                vec![
                    left(r.revision.as_str()),
                    right(r.replica_set.revision.to_string()),
                    right(format!(
                        "{}/{}",
                        r.replica_set.ready_replicas, r.replica_set.replicas
                    )),
                ]
            }))
            .collect();
        page.table("    ", rows);
    }
}

fn check_fix(name: &str, attribute: Option<&str>) -> String {
    let attribute = attribute.unwrap_or_default();
    match name {
        "spans_found" => "no SERVER span matched: check --namespace, --deployment, and --route, that the app exports its spans, and that the k8s_attributes processor of the Collector sets k8s.namespace.name and k8s.deployment.name".to_owned(),
        "revision_hash" => format!(
            "set the resource attribute {attribute} to the pod-template-hash label of the Pod with the k8s_attributes processor of the Collector, or name the attribute that holds the revision with --revision-attribute"
        ),
        "run_id" => format!(
            "copy the x-revgate-run-id header of each request to the string attribute {attribute}, with the transform processor of the Collector from the captured header http.request.header.x-revgate-run-id, or name the string attribute that holds the run ID with --run-id-attribute"
        ),
        "status_code" => format!(
            "set {attribute} to a whole number from 100 to 599, or name the attribute that holds the status with --status-attribute, such as http.status_code of the older HTTP conventions"
        ),
        _ => "name each SERVER span {method} {route}, such as GET /checkout".to_owned(),
    }
}

fn result_cell(result: CheckOutcome) -> Cell {
    match result {
        CheckOutcome::Ok => tone_cell(Tone::Good, "ok"),
        CheckOutcome::Failed => tone_cell(Tone::Bad, "failed"),
    }
}

fn doctor(page: &mut Page, output: &DoctorOutput) {
    let failed = output
        .checks
        .iter()
        .filter(|check| matches!(check.result(), CheckOutcome::Failed))
        .count();
    let summary = match output.checks.first() {
        Some(CheckOutput::SpansFound { spans, .. }) if failed == 0 => {
            format!("every check passed in {}", count(*spans, "span", "spans"))
        }
        _ => format!(
            "{failed} of {} failed",
            count(output.checks.len(), "check", "checks")
        ),
    };
    page.headline(output.status, &summary);
    if output.truncated {
        page.text("  doctor read only the latest spans: more spans matched");
    }
    page.blank();
    let rows: Vec<Vec<Cell>> = output
        .checks
        .iter()
        .map(|check| match check {
            CheckOutput::SpansFound {
                name,
                result,
                spans,
            } => vec![
                result_cell(*result),
                left(*name),
                left(count(*spans, "span", "spans")),
            ],
            CheckOutput::Span {
                name,
                result,
                failing,
                ..
            } => vec![
                result_cell(*result),
                left(*name),
                left(format!("{failing} failing")),
            ],
        })
        .collect();
    for (check, line) in output.checks.iter().zip(layout("  ", rows)) {
        page.lines.push(line);
        if matches!(check.result(), CheckOutcome::Failed) {
            let (name, attribute, trace_ids) = match check {
                CheckOutput::SpansFound { name, .. } => (*name, None, &[][..]),
                CheckOutput::Span {
                    name,
                    attribute,
                    trace_ids,
                    ..
                } => (*name, attribute.as_deref(), trace_ids.as_slice()),
            };
            page.text(format!("          fix     {}", check_fix(name, attribute)));
            for (index, trace_id) in trace_ids.iter().enumerate() {
                let label = if index == 0 { "traces" } else { "" };
                page.text(format!("          {label:<6}  {trace_id}"));
            }
        }
    }
}

impl CheckOutput {
    fn result(&self) -> CheckOutcome {
        match self {
            CheckOutput::SpansFound { result, .. } | CheckOutput::Span { result, .. } => *result,
        }
    }
}

fn failure(page: &mut Page, output: &FailureOutput) {
    let summary = match output.status {
        Status::ClusterFailed => "revgate could not read the Deployment from the Kubernetes API",
        _ => "the query to the trace store failed",
    };
    page.headline(output.status, summary);
    page.blank();
    page.text(format!("  error  {}", output.error));
}

fn not_found(page: &mut Page, output: &NotFoundOutput) {
    page.headline(
        output.status,
        &format!("the trace store holds no span of trace {}", output.trace_id),
    );
    page.blank();
    page.text("  the app may not have exported the trace yet, or the ID names no trace");
}

fn trace(page: &mut Page, output: &TraceOutput) {
    let spans = if output.spans.len() == output.span_count {
        count(output.span_count, "span", "spans")
    } else {
        format!("{} of {} spans", output.spans.len(), output.span_count)
    };
    page.headline(
        output.status,
        &format!("trace {}, {spans}", output.trace_id),
    );
    if output.truncated {
        page.text("  some spans, exceptions, or texts were left out or cut");
    }
    page.blank();
    let mut tree = Tree::new(&output.spans);
    for line in tree.lines() {
        let mut indented = vec![plain("  ")];
        indented.extend(line);
        page.lines.push(indented);
    }
}

/// The spans of a trace as a tree by parent. A span whose parent is not in the view is a
/// root, and a span that no root reaches, in a cycle of parents, starts a tree of its own.
struct Tree<'a> {
    spans: &'a [SpanOutput],
    children: BTreeMap<&'a str, Vec<usize>>,
    roots: Vec<usize>,
    drawn: BTreeSet<usize>,
    lines: Vec<Line>,
}

impl<'a> Tree<'a> {
    fn new(spans: &'a [SpanOutput]) -> Self {
        let ids: BTreeSet<&str> = spans.iter().map(|s| s.span_id.as_str()).collect();
        let mut children: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        let mut roots = Vec::new();
        for (index, span) in spans.iter().enumerate() {
            match span.parent_span_id.as_deref().filter(|p| ids.contains(p)) {
                Some(parent) => children.entry(parent).or_default().push(index),
                None => roots.push(index),
            }
        }
        Self {
            spans,
            children,
            roots,
            drawn: BTreeSet::new(),
            lines: Vec::new(),
        }
    }

    fn lines(&mut self) -> Vec<Line> {
        let starts: Vec<usize> = self
            .roots
            .iter()
            .copied()
            .chain(0..self.spans.len())
            .collect();
        for index in starts {
            self.draw(index, "", "");
        }
        std::mem::take(&mut self.lines)
    }

    fn draw(&mut self, index: usize, lead: &str, rest: &str) {
        let Some(span) = self.spans.get(index) else {
            return;
        };
        if !self.drawn.insert(index) {
            return;
        }
        self.lines.push(span_line(lead, span));
        let kids: Vec<usize> = self
            .children
            .get(span.span_id.as_str())
            .map(|kids| {
                kids.iter()
                    .copied()
                    .filter(|k| !self.drawn.contains(k))
                    .collect()
            })
            .unwrap_or_default();
        let under = if kids.is_empty() { "    " } else { "│   " };
        let detail = format!("{rest}{under}");
        if let Some(message) = &span.status_message {
            self.lines
                .push(vec![plain(format!("{detail}message    {message}"))]);
        }
        for exception in &span.exceptions {
            let text = match (&exception.type_name, &exception.message) {
                (Some(type_name), Some(message)) => format!("{type_name}: {message}"),
                (Some(type_name), None) => type_name.clone(),
                (None, Some(message)) => message.clone(),
                (None, None) => String::new(),
            };
            self.lines
                .push(vec![plain(format!("{detail}exception  {text}"))]);
        }
        let last = kids.len().saturating_sub(1);
        for (position, kid) in kids.into_iter().enumerate() {
            let (branch, below) = if position == last {
                ("└── ", "    ")
            } else {
                ("├── ", "│   ")
            };
            self.draw(kid, &format!("{rest}{branch}"), &format!("{rest}{below}"));
        }
    }
}

fn span_line(lead: &str, span: &SpanOutput) -> Line {
    let mut line = vec![
        plain(lead),
        plain(span.name.as_str()),
        plain(format!("  {}", span.kind)),
    ];
    if let Some(service) = &span.service {
        line.push(plain(format!("  {service}")));
    }
    line.push(plain(format!("  {}  ", duration(span.duration_ns))));
    let failed = span.status_code == "error";
    line.push(if failed {
        toned(Tone::Bad, span.status_code)
    } else {
        plain(span.status_code)
    });
    if let Some(code) = span.http_status {
        let text = format!("HTTP {code}");
        line.push(plain("  "));
        line.push(if code >= 500 {
            toned(Tone::Bad, text)
        } else {
            plain(text)
        });
    }
    if let Some(revision) = &span.revision {
        line.push(plain(format!("  revision {revision}")));
    }
    line
}

fn send(page: &mut Page, output: &SendOutput) {
    page.headline(
        output.status,
        &format!(
            "{} of {} answered",
            output.answered,
            count(output.requested, "request", "requests")
        ),
    );
    page.blank();
    let mut facts = vec![
        vec![left("run"), left(output.run_id.as_str())],
        vec![left("requested"), left(output.requested.to_string())],
        vec![left("sent"), left(output.sent.to_string())],
        vec![left("answered"), left(output.answered.to_string())],
    ];
    if let Some(error) = &output.error {
        facts.push(vec![left("error"), left(error.as_str())]);
    }
    page.table("  ", facts);
    if !output.revisions.is_empty() {
        page.blank();
        let rows = std::iter::once(vec![left("revision"), right("answered"), left("statuses")])
            .chain(output.revisions.iter().map(|r| {
                let statuses: Vec<String> = r
                    .statuses
                    .iter()
                    .map(|(status, n)| format!("{status}: {n}"))
                    .collect();
                vec![
                    left(r.revision.as_deref().unwrap_or("none")),
                    right(r.answered.to_string()),
                    left(statuses.join(", ")),
                ]
            }))
            .collect();
        page.table("  ", rows);
    }
    if output.truncated {
        page.text("  more revisions answered than the list holds");
    }
    let evidence: Vec<Vec<Cell>> = output
        .revisions
        .iter()
        .flat_map(|r| {
            evidence_rows(&r.evidence).into_iter().map(|mut row| {
                row.push(left(r.revision.as_deref().unwrap_or("none")));
                row
            })
        })
        .collect();
    if !evidence.is_empty() {
        page.blank();
        page.text("  evidence");
        page.table("    ", evidence);
    }
}

/// A command to run next: the words that this run knows, and the flags that it still needs.
struct Next {
    words: Vec<String>,
    missing: Vec<&'static str>,
}

impl Next {
    fn new(command: &str) -> Self {
        Self {
            words: vec!["revgate".to_owned(), command.to_owned()],
            missing: Vec::new(),
        }
    }

    fn word(mut self, word: &str) -> Self {
        self.words.push(word.to_owned());
        self
    }

    fn flag(mut self, flag: &'static str, value: Option<&str>) -> Self {
        match value {
            Some(value) => self.words.extend([flag.to_owned(), value.to_owned()]),
            None => self.missing.push(flag),
        }
        self
    }

    fn filter(mut self, flag: &'static str, value: Option<&str>) -> Self {
        if let Some(value) = value {
            self.words.extend([flag.to_owned(), value.to_owned()]);
        }
        self
    }

    fn deployment(self, rerun: &Rerun) -> Self {
        self.flag(
            "--namespace",
            rerun.namespace.as_ref().map(Namespace::as_str),
        )
        .flag(
            "--deployment",
            rerun.deployment.as_ref().map(DeploymentName::as_str),
        )
    }

    fn store(mut self, rerun: &Rerun) -> Self {
        for flag in &rerun.store {
            self = self.flag(flag.flag, flag.value.as_deref());
        }
        self
    }

    fn lines(&self) -> Vec<Line> {
        let words: Vec<String> = self.words.iter().map(|w| quote(w)).collect();
        let mut lines = vec![vec![plain(format!("  {}", words.join(" ")))]];
        if !self.missing.is_empty() {
            lines.push(vec![plain(format!("    add {}", and_list(&self.missing)))]);
        }
        lines
    }
}

fn and_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [first, second] => format!("{first} and {second}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

/// A word as the shell reads it: unchanged when it has only characters that the shell
/// does not interpret, otherwise in single quotes.
fn quote(word: &str) -> String {
    let safe = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c));
    if safe {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

fn run_id(rerun: &Rerun) -> Option<&str> {
    rerun.run_id.as_ref().map(RunId::as_str)
}

fn route(rerun: &Rerun) -> Option<&str> {
    rerun.route.as_ref().map(Route::as_str)
}

fn trace_next(trace_id: &str, rerun: &Rerun) -> Next {
    Next::new("trace").word(trace_id).store(rerun)
}

fn doctor_next(rerun: &Rerun, route: Option<&str>) -> Next {
    Next::new("doctor")
        .deployment(rerun)
        .filter("--run-id", run_id(rerun))
        .filter("--route", route)
        .store(rerun)
}

fn revisions_next(rerun: &Rerun) -> Next {
    Next::new("revisions")
        .deployment(rerun)
        .filter("--run-id", run_id(rerun))
        .filter("--route", route(rerun))
        .store(rerun)
}

/// `compare` for the last two revisions, the older as the baseline. The fewest spans of the
/// two is the expected count only when the run and the route narrowed them as compare will.
fn compare_next(revisions: &[&RevisionOutput], rerun: &Rerun) -> Vec<Next> {
    let [.., baseline, candidate] = revisions else {
        return if revisions.is_empty() {
            vec![doctor_next(rerun, route(rerun))]
        } else {
            Vec::new()
        };
    };
    let expected = (rerun.run_id.is_some() && rerun.route.is_some())
        .then(|| baseline.observed.min(candidate.observed).to_string());
    vec![
        Next::new("compare")
            .deployment(rerun)
            .flag("--run-id", run_id(rerun))
            .flag("--route", route(rerun))
            .flag("--baseline", Some(&baseline.revision))
            .flag("--candidate", Some(&candidate.revision))
            .flag("--expected-per-revision", expected.as_deref())
            .store(rerun),
    ]
}

fn next(output: &Output, rerun: &Rerun) -> Vec<Next> {
    match output {
        Output::Compare(output) if output.coverage.is_some() => vec![],
        Output::Routes(output)
            if matches!(
                output.rate_from,
                Some(RateSource::Prometheus | RateSource::Clickhouse)
            ) =>
        {
            vec![]
        }
        Output::Compare(output) => {
            let doctor =
                (output.status == Status::Inconclusive).then(|| doctor_next(rerun, route(rerun)));
            let trace = output
                .evidence
                .first()
                .map(|e| trace_next(&e.trace_id, rerun));
            doctor.into_iter().chain(trace).collect()
        }
        Output::Routes(output) => {
            let order = worst_first(output);
            let doctor = order
                .iter()
                .find(|route| route.status == Status::Inconclusive)
                .map(|route| doctor_next(rerun, Some(&route.route)));
            let trace = order
                .iter()
                .find_map(|route| route.evidence.first())
                .map(|e| trace_next(&e.trace_id, rerun));
            doctor.into_iter().chain(trace).collect()
        }
        Output::Revisions(output) => {
            compare_next(&output.revisions.iter().collect::<Vec<_>>(), rerun)
        }
        Output::ClusterRevisions(output) => compare_next(
            &output
                .revisions
                .iter()
                .map(|r| &r.spans)
                .collect::<Vec<_>>(),
            rerun,
        ),
        Output::Doctor(output) if output.status == Status::Ok => vec![revisions_next(rerun)],
        Output::Doctor(output) => output
            .checks
            .iter()
            .find_map(|check| match check {
                CheckOutput::Span { trace_ids, .. } => trace_ids.first(),
                CheckOutput::SpansFound { .. } => None,
            })
            .map(|trace_id| trace_next(trace_id, rerun))
            .into_iter()
            .collect(),
        Output::Send(output) => vec![
            Next::new("revisions")
                .flag("--namespace", None)
                .flag("--deployment", None)
                .flag("--run-id", Some(&output.run_id)),
        ],
        Output::Failure(_) | Output::Trace(_) | Output::NotFound(_) => Vec::new(),
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use std::collections::BTreeMap;
    use std::num::NonZeroU64;

    use super::*;
    use crate::diagnosis::{Check, CheckResult, Diagnosis};
    use crate::domain::AttributeNames;
    use crate::domain::{
        ClusterRevision, ClusterSummary, ClusterView, HttpStatus, ReplicaSetState, RevisionSummary,
        RevisionTally, Timestamp,
    };
    use crate::report;
    use crate::send::{RevisionAnswers, SendTally};
    use crate::trace::{Exception, SpanKind, SpanStatus, TraceSpan, TraceView};
    use crate::verdict::{
        Evidence, InconclusiveReason, Latency, P95s, Resolution, RouteVerdict, Verdict, Warning,
    };

    const OLDER: &str = "64b8d95f77";
    const NEWER: &str = "75bc9649b6";
    const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";

    fn rerun() -> Rerun {
        Rerun {
            store: vec![StoreFlag {
                flag: "--imbh-url",
                value: Some("http://imbh:4318".to_owned()),
            }],
            namespace: Some("demo".parse().unwrap()),
            deployment: Some("checkout".parse().unwrap()),
            run_id: Some("smoke-42".parse().unwrap()),
            route: Some("GET /checkout".parse().unwrap()),
        }
    }

    fn tally(revision: &str, observed: u64, http_5xx: u64) -> RevisionTally {
        RevisionTally {
            revision: revision.parse().unwrap(),
            observed,
            http_5xx,
        }
    }

    fn evidence(id: &str, status: u16) -> Evidence {
        Evidence {
            trace_id: id.parse().unwrap(),
            http_status: HttpStatus::try_from(status).unwrap(),
        }
    }

    fn resolution(warnings: &[Warning]) -> Resolution {
        Resolution {
            per_failure_pp: 0.5,
            interval_pp: (2.25, 9.75),
            warnings: warnings.to_vec(),
        }
    }

    fn compare_report(verdict: Verdict, candidate: RevisionTally, evidence: &[Evidence]) -> Report {
        report::verdict(
            &verdict,
            &tally(OLDER, 200, 2),
            &candidate,
            evidence,
            NonZeroU64::new(100).unwrap(),
            "1".parse().unwrap(),
        )
    }

    fn summary(revision: &str, observed: u64, http_5xx: u64, start: i64) -> RevisionSummary {
        RevisionSummary {
            tally: tally(revision, observed, http_5xx),
            first_seen: Timestamp::from_unix_nanos(start),
            last_seen: Timestamp::from_unix_nanos(start + 2_500_000_000),
        }
    }

    fn span(id: &str, parent: Option<&str>, name: &str) -> TraceSpan {
        TraceSpan {
            trace_id: TRACE.parse().unwrap(),
            span_id: id.parse().unwrap(),
            parent_span_id: parent.map(|p| p.parse().unwrap()),
            name: name.to_owned(),
            kind: SpanKind::Internal,
            service: Some("checkout".to_owned()),
            start_time: Timestamp::from_unix_nanos(1_795_923_924_449_006_000),
            duration_ns: 31_835,
            status: SpanStatus::Unset,
            status_message: None,
            http_status: None,
            revision: None,
            exceptions: Vec::new(),
        }
    }

    fn lines(lines: &[&str]) -> String {
        lines.join("\n")
    }

    fn regression() -> Report {
        compare_report(
            Verdict::Regression {
                delta_pp: 6.0,
                resolution: resolution(&[]),
            },
            tally(NEWER, 200, 14),
            &[
                evidence(TRACE, 500),
                evidence("1eb12c8ba6e46486ebf886a21d6887a7", 503),
            ],
        )
    }

    #[test]
    fn a_regression_shows_the_verdict_the_tallies_the_allowance_and_the_evidence() {
        assert_eq!(
            render(&regression(), &rerun(), false),
            lines(&[
                "REGRESSION  the 5xx rate of the candidate rose by more than the allowance",
                "",
                "  revision    requests  5xx   rate",
                "  64b8d95f77       200    2  1.00%  baseline",
                "  75bc9649b6       200   14  7.00%  candidate",
                "",
                "  difference  +6 pp",
                "  allowed     1 pp",
                "  resolution  0.5 pp per failed request",
                "  interval    +2.25 to +9.75 pp (95%)",
                "  expected    100 spans per revision",
                "",
                "  evidence",
                "    4bf92f3577b34da6a3ce929d0e0e4736  HTTP 500",
                "    1eb12c8ba6e46486ebf886a21d6887a7  HTTP 503",
                "",
                "next",
                "  revgate trace 4bf92f3577b34da6a3ce929d0e0e4736 --imbh-url http://imbh:4318",
            ])
        );
    }

    fn route_verdict(route: &str, verdict: Verdict, candidate: RevisionTally) -> RouteVerdict {
        RouteVerdict {
            route: route.parse().unwrap(),
            verdict,
            latency: None,
            baseline: tally(OLDER, 200, 2),
            candidate,
            evidence: Vec::new(),
        }
    }

    #[test]
    fn mutation_ceiling_is_compare_only_for_one_or_many_routes() {
        use crate::domain::{GateAction, Percentage};
        use crate::verdict::Policy;
        let ceiling = "99.99".parse::<Percentage>().unwrap();
        assert_eq!(ceiling.value(), 99.99);
        let floor = NonZeroU64::new(100).unwrap();
        let routes: Vec<_> = ["GET /a", "POST /b"]
            .into_iter()
            .map(|name| {
                let candidate = tally(NEWER, 200, 0);
                let verdict = crate::verdict::judge(
                    &tally(OLDER, 200, 2),
                    &candidate,
                    floor,
                    "15".parse().unwrap(),
                );
                route_verdict(name, verdict, candidate)
            })
            .collect();
        for len in [1, 2] {
            let output = report::compare_with_policy(
                &routes[..len],
                floor,
                "15".parse().unwrap(),
                None,
                Policy {
                    ceiling: Some(ceiling),
                    ..Policy::default()
                },
            );
            assert_eq!(output.status, Status::Pass);
            assert_eq!(output.gate_action(), GateAction::Nothing);
            let text = render(&output, &rerun(), false);
            assert!(
                text.contains(if len == 1 {
                    "per-route checks"
                } else {
                    "combined checks across 2 routes"
                }),
                "{text}"
            );
        }
    }

    #[test]
    fn mutation_gate_distinguishes_compare_only_and_incomplete_probes() {
        use crate::domain::GateAction::{Nothing, Resume, Undo};
        use crate::verdict::Policy;
        let floor = NonZeroU64::new(100).unwrap();
        for len in [1, 2] {
            for regression in [false, true] {
                let make_routes = |floor| {
                    let mut routes = vec![];
                    for name in ["GET /a", "POST /b"].into_iter().take(len) {
                        let cand = tally(NEWER, 200, if regression { 40 } else { 0 });
                        let verdict = crate::verdict::judge(
                            &tally(OLDER, 200, 2),
                            &cand,
                            floor,
                            "15".parse().unwrap(),
                        );
                        routes.push(route_verdict(name, verdict, cand));
                    }
                    routes
                };
                let routes = make_routes(floor);
                let compare = |policy| {
                    report::compare_with_policy(&routes, floor, "15".parse().unwrap(), None, policy)
                };
                let short_floor = NonZeroU64::new(500).unwrap();
                let short_routes = make_routes(short_floor);
                let short =
                    report::compare(&short_routes, short_floor, "15".parse().unwrap(), None);
                let text = render(&short, &rerun(), false);
                assert!(text.contains("revgate doctor"), "{text}");
                let normal = if regression { Undo } else { Resume };
                let default = compare(Policy::default());
                assert_eq!(default.gate_action(), normal);
                let text = render(&default, &rerun(), false);
                assert!(text.contains("the 5xx rate of the candidate"), "{text}");
                assert!(!text.contains("per-route checks"), "{text}");
                assert!(!text.contains("combined checks"), "{text}");
                let strict = compare(Policy {
                    strict: true,
                    ..Policy::default()
                });
                assert_eq!(strict.gate_action(), normal);
                assert!(!render(&strict, &rerun(), false).contains("unanswered"));
                for policy in [
                    Policy {
                        ceiling: Some("25".parse().unwrap()),
                        ..Policy::default()
                    },
                    Policy {
                        incomplete_probes: true,
                        ..Policy::default()
                    },
                ] {
                    let output = compare(policy);
                    assert_eq!(output.gate_action(), Nothing);
                    let text = render(&output, &rerun(), false);
                    assert_eq!(
                        text.contains("probe replies and observed spans do not match"),
                        policy.incomplete_probes,
                        "{text}"
                    );
                    assert!(
                        text.contains(if len == 1 {
                            "per-route checks"
                        } else {
                            "combined checks across 2 routes"
                        }),
                        "{text}"
                    );
                }
            }
        }
    }

    #[test]
    fn mutation_aligned_deadlines_never_request_traces_or_change_rollouts() {
        use crate::domain::{Coverage, DeadlineSample, GateAction};
        for len in [1, 2] {
            for (source, label) in [
                (RateSource::Prometheus, "Prometheus"),
                (RateSource::Clickhouse, "ClickHouse"),
            ] {
                for status in [Status::Pass, Status::Regression, Status::Inconclusive] {
                    let floor = NonZeroU64::new(100).unwrap();
                    let routes: Vec<_> = ["GET /a", "POST /b"]
                        .into_iter()
                        .take(len)
                        .map(|name| {
                            let cand = tally(
                                NEWER,
                                200,
                                if status == Status::Regression { 40 } else { 0 },
                            );
                            route_verdict(
                                name,
                                crate::verdict::judge(
                                    &tally(OLDER, 200, 2),
                                    &cand,
                                    floor,
                                    "5".parse().unwrap(),
                                ),
                                cand,
                            )
                        })
                        .collect();
                    let coverage = Coverage {
                        reason: "complete",
                        baseline_pods: 1,
                        candidate_pods: 1,
                        deadline: Some(DeadlineSample {
                            milliseconds: NonZeroU64::new(2000).unwrap(),
                            minimum: "99".parse().unwrap(),
                            baseline: Ok(200),
                            candidate: if status == Status::Inconclusive {
                                Err("missing_deadline_bucket")
                            } else {
                                Ok(200)
                            },
                        }),
                    };
                    let output = report::compare(&routes, floor, "5".parse().unwrap(), None)
                        .aligned(source, vec![coverage; len]);
                    assert_eq!(output.status, status);
                    assert_eq!(output.gate_action(), GateAction::Nothing);
                    let text = render(&output, &rerun(), false);
                    assert!(text.contains(label), "{text}");
                    assert!(
                        text.contains(if len == 1 {
                            "per-route checks"
                        } else {
                            "combined checks across 2 routes"
                        }),
                        "{text}"
                    );
                    assert!(!text.contains("revgate doctor"), "{text}");
                }
            }
        }
    }

    #[test]
    fn several_routes_show_the_worst_first_and_each_route_as_it_would_show_alone() {
        let pass = route_verdict(
            "GET /",
            Verdict::Pass {
                delta_pp: -1.0,
                resolution: resolution(&[]),
            },
            tally(NEWER, 200, 0),
        );
        let short = route_verdict(
            "GET /a b",
            Verdict::Inconclusive {
                reason: InconclusiveReason::InsufficientSpans,
            },
            tally(NEWER, 0, 0),
        );
        let regressed = RouteVerdict {
            evidence: vec![evidence(TRACE, 500)],
            ..route_verdict(
                "POST /cart",
                Verdict::Regression {
                    delta_pp: 6.0,
                    resolution: resolution(&[]),
                },
                tally(NEWER, 200, 14),
            )
        };
        let report = report::compare(
            &[pass, short, regressed],
            NonZeroU64::new(100).unwrap(),
            "1".parse().unwrap(),
            None,
        );
        let rerun = Rerun {
            route: None,
            ..rerun()
        };
        assert_eq!(
            render(&report, &rerun, false),
            lines(&[
                "REGRESSION  the 5xx rate of the candidate rose by more than the allowance on 1 of 3 routes",
                "",
                "  status        difference  route",
                "  REGRESSION    +6 pp       POST /cart",
                "  INCONCLUSIVE  -           GET /a b",
                "  PASS          -1 pp       GET /",
                "",
                "route  POST /cart",
                "  REGRESSION  the 5xx rate of the candidate rose by more than the allowance",
                "",
                "    revision    requests  5xx   rate",
                "    64b8d95f77       200    2  1.00%  baseline",
                "    75bc9649b6       200   14  7.00%  candidate",
                "",
                "    difference  +6 pp",
                "    allowed     1 pp",
                "    resolution  0.5 pp per failed request",
                "    interval    +2.25 to +9.75 pp (95%)",
                "    expected    100 spans per revision",
                "",
                "    evidence",
                "      4bf92f3577b34da6a3ce929d0e0e4736  HTTP 500",
                "",
                "route  GET /a b",
                "  INCONCLUSIVE  fewer spans than expected: the candidate has 0 of 100",
                "",
                "    revision    requests  5xx   rate",
                "    64b8d95f77       200    2  1.00%  baseline",
                "    75bc9649b6         0    0      -  candidate",
                "",
                "    allowed   1 pp",
                "    expected  100 spans per revision",
                "",
                "route  GET /",
                "  PASS  the 5xx rate of the candidate did not rise",
                "",
                "    revision    requests  5xx   rate",
                "    64b8d95f77       200    2  1.00%  baseline",
                "    75bc9649b6       200    0  0.00%  candidate",
                "",
                "    difference  -1 pp",
                "    allowed     1 pp",
                "    resolution  0.5 pp per failed request",
                "    interval    +2.25 to +9.75 pp (95%)",
                "    expected    100 spans per revision",
                "",
                "next",
                "  revgate doctor --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /a b' --imbh-url http://imbh:4318",
                "  revgate trace 4bf92f3577b34da6a3ce929d0e0e4736 --imbh-url http://imbh:4318",
            ])
        );
    }

    fn with_p95(route: &str, verdict: Verdict, latency: Latency) -> RouteVerdict {
        RouteVerdict {
            latency: Some(latency),
            ..route_verdict(route, verdict, tally(NEWER, 200, 2))
        }
    }

    fn p95s(baseline_ns: u64, candidate_ns: u64) -> P95s {
        P95s {
            baseline_ns,
            candidate_ns,
        }
    }

    fn rate_pass() -> Verdict {
        Verdict::Pass {
            delta_pp: 0.0,
            resolution: resolution(&[]),
        }
    }

    fn with_limit(judged: &[RouteVerdict]) -> Report {
        report::compare(
            judged,
            NonZeroU64::new(100).unwrap(),
            "1".parse().unwrap(),
            Some("20".parse().unwrap()),
        )
    }

    #[test]
    fn a_slow_candidate_shows_both_p95s_the_increase_and_the_limit() {
        let report = with_limit(&[with_p95(
            "GET /checkout",
            rate_pass(),
            Latency::Regression(p95s(120_000_000, 150_000_000)),
        )]);
        assert_eq!(
            render(&report, &rerun(), false),
            lines(&[
                "REGRESSION  the p95 latency of the candidate rose by more than the allowance",
                "",
                "  revision    requests  5xx   rate",
                "  64b8d95f77       200    2  1.00%  baseline",
                "  75bc9649b6       200    2  1.00%  candidate",
                "",
                "  difference   0 pp",
                "  allowed      1 pp",
                "  resolution   0.5 pp per failed request",
                "  interval     +2.25 to +9.75 pp (95%)",
                "  p95          120.0 ms to 150.0 ms (+25%)",
                "  p95 allowed  +20%",
                "  expected     100 spans per revision",
            ])
        );
    }

    #[test]
    fn the_headline_names_each_check_that_regressed_or_the_missing_p95() {
        let headline = |verdict: Verdict, latency: Latency| {
            let report = with_limit(&[with_p95("GET /checkout", verdict, latency)]);
            render(&report, &rerun(), false)
                .lines()
                .next()
                .unwrap()
                .to_owned()
        };
        let both = headline(
            Verdict::Regression {
                delta_pp: 6.0,
                resolution: resolution(&[]),
            },
            Latency::Regression(p95s(100, 200)),
        );
        assert_eq!(
            both,
            "REGRESSION  the 5xx rate and the p95 latency of the candidate rose by more than their allowances"
        );
        let unknown = headline(
            rate_pass(),
            Latency::Inconclusive {
                baseline_p95_ns: Some(100),
                candidate_p95_ns: None,
            },
        );
        assert_eq!(
            unknown,
            "INCONCLUSIVE  the candidate has no request without a 5xx, so it has no p95"
        );
        let rate_only = headline(
            Verdict::Regression {
                delta_pp: 6.0,
                resolution: resolution(&[]),
            },
            Latency::Pass(p95s(100, 110)),
        );
        assert_eq!(
            rate_only,
            "REGRESSION  the 5xx rate of the candidate rose by more than the allowance"
        );
        let within = headline(rate_pass(), Latency::Pass(p95s(100, 120)));
        assert_eq!(
            within,
            "PASS  the 5xx rate and the p95 latency of the candidate stayed within their allowances"
        );
    }

    #[test]
    fn a_missing_p95_or_a_baseline_p95_of_0_shows_no_percent() {
        let report = with_limit(&[with_p95(
            "GET /checkout",
            rate_pass(),
            Latency::Inconclusive {
                baseline_p95_ns: None,
                candidate_p95_ns: None,
            },
        )]);
        let text = render(&report, &rerun(), false);
        assert!(text.contains("\n  p95          none to none\n"), "{text}");
        let report = with_limit(&[with_p95(
            "GET /checkout",
            rate_pass(),
            Latency::Regression(p95s(0, 5)),
        )]);
        let text = render(&report, &rerun(), false);
        assert!(text.contains("\n  p95          0 ns to 5 ns\n"), "{text}");
    }

    #[test]
    fn several_routes_with_a_p95_limit_count_every_check_and_show_each_increase() {
        let report = with_limit(&[
            with_p95("GET /", rate_pass(), Latency::Pass(p95s(100, 110))),
            with_p95(
                "POST /cart",
                rate_pass(),
                Latency::Regression(p95s(100, 150)),
            ),
        ]);
        let rerun = Rerun {
            route: None,
            ..rerun()
        };
        let text = render(&report, &rerun, false);
        let head: Vec<&str> = text.lines().take(5).collect();
        assert_eq!(
            head,
            [
                "REGRESSION  a check of the candidate rose by more than its allowance on 1 of 2 routes",
                "",
                "  status      difference  p95   route",
                "  REGRESSION  0 pp        +50%  POST /cart",
                "  PASS        0 pp        +10%  GET /",
            ]
        );
        let all_pass = with_limit(&[
            with_p95("GET /", rate_pass(), Latency::Pass(p95s(100, 110))),
            with_p95(
                "POST /cart",
                rate_pass(),
                Latency::Inconclusive {
                    baseline_p95_ns: None,
                    candidate_p95_ns: Some(1),
                },
            ),
        ]);
        let first = render(&all_pass, &rerun, false);
        assert_eq!(
            first.lines().next().unwrap(),
            "INCONCLUSIVE  fewer spans than expected or no p95 on 1 of 2 routes"
        );
        let pass = with_limit(&[with_p95(
            "GET /",
            rate_pass(),
            Latency::Pass(p95s(100, 110)),
        )]);
        let pass_routes = with_limit(&[
            with_p95("GET /", rate_pass(), Latency::Pass(p95s(100, 110))),
            with_p95("GET /b", rate_pass(), Latency::Pass(p95s(100, 100))),
        ]);
        assert!(render(&pass, &rerun, false).starts_with("PASS"));
        assert_eq!(
            render(&pass_routes, &rerun, false).lines().next().unwrap(),
            "PASS  the 5xx rate and the p95 latency of the candidate stayed within their allowances on all 2 routes"
        );
    }

    #[test]
    fn the_headline_of_several_routes_counts_the_short_ones_or_says_all_passed() {
        let short = |route: &str| {
            route_verdict(
                route,
                Verdict::Inconclusive {
                    reason: InconclusiveReason::InsufficientSpans,
                },
                tally(NEWER, 0, 0),
            )
        };
        let pass = |route: &str| {
            route_verdict(
                route,
                Verdict::Pass {
                    delta_pp: 0.0,
                    resolution: resolution(&[]),
                },
                tally(NEWER, 200, 2),
            )
        };
        let headline = |judged: &[RouteVerdict]| {
            let report = report::compare(
                judged,
                NonZeroU64::new(100).unwrap(),
                "1".parse().unwrap(),
                None,
            );
            render(&report, &rerun(), false)
                .lines()
                .next()
                .unwrap()
                .to_owned()
        };
        assert_eq!(
            headline(&[short("GET /a"), pass("GET /b"), short("GET /c")]),
            "INCONCLUSIVE  fewer spans than expected on 2 of 3 routes"
        );
        assert_eq!(
            headline(&[pass("GET /a"), pass("GET /b")]),
            "PASS  the 5xx rate of the candidate stayed within the allowance on all 2 routes"
        );
    }

    #[test]
    fn each_warning_is_a_line_that_starts_with_the_word_warning() {
        let report = report::verdict(
            &Verdict::Pass {
                delta_pp: 0.0,
                resolution: Resolution {
                    per_failure_pp: 1.0,
                    interval_pp: (-2.704154483456848, 2.704154483456848),
                    warnings: vec![
                        Warning::AllowanceBelowResolution,
                        Warning::AllowanceWithinChance,
                    ],
                },
            },
            &tally(OLDER, 100, 0),
            &tally(NEWER, 100, 0),
            &[],
            NonZeroU64::new(100).unwrap(),
            "0.5".parse().unwrap(),
        );
        let text = render(&report, &rerun(), false);
        assert_eq!(
            text,
            lines(&[
                "PASS  the 5xx rate of the candidate did not rise",
                "",
                "  revision    requests  5xx   rate",
                "  64b8d95f77       100    0  0.00%  baseline",
                "  75bc9649b6       100    0  0.00%  candidate",
                "",
                "  difference  0 pp",
                "  allowed     0.5 pp",
                "  resolution  1 pp per failed request",
                "  interval    -2.7 to +2.7 pp (95%)",
                "  expected    100 spans per revision",
                "",
                "  warning  the allowance is below the resolution: one failed request decides the verdict",
                "  warning  the allowance is inside the interval: chance alone can decide the verdict at these counts",
            ])
        );
        let colored = render(&report, &rerun(), true);
        assert_eq!(
            colored
                .matches("\u{1b}[1;33mwarning\u{1b}[0m  the allowance")
                .count(),
            2,
            "{colored}"
        );
    }

    #[test]
    fn a_resolution_below_a_hundredth_of_a_point_keeps_two_digits() {
        let report = compare_report(
            Verdict::Pass {
                delta_pp: 0.0,
                resolution: Resolution {
                    per_failure_pp: 100.0 / 30_000.0,
                    interval_pp: (-0.0161, 0.0161),
                    warnings: Vec::new(),
                },
            },
            tally(NEWER, 30_000, 0),
            &[],
        );
        let text = render(&report, &rerun(), false);
        assert!(
            text.contains("\n  resolution  0.0033 pp per failed request\n"),
            "{text}"
        );
        assert!(
            text.contains("\n  interval    -0.02 to +0.02 pp (95%)\n"),
            "{text}"
        );
    }

    #[test]
    fn an_interval_end_next_to_the_allowance_keeps_the_digits_that_order_them() {
        let report = compare_report(
            Verdict::Pass {
                delta_pp: 0.25,
                resolution: Resolution {
                    per_failure_pp: 0.5,
                    interval_pp: (-0.5, 0.999),
                    warnings: vec![Warning::AllowanceWithinChance],
                },
            },
            tally(NEWER, 200, 3),
            &[],
        );
        let text = render(&report, &rerun(), false);
        assert!(
            text.contains("\n  interval    -0.5 to +0.999 pp (95%)\n"),
            "{text}"
        );
    }

    #[test]
    fn color_marks_the_status_word_and_nothing_else() {
        let pass = compare_report(
            Verdict::Pass {
                delta_pp: 0.5,
                resolution: resolution(&[]),
            },
            tally(NEWER, 200, 3),
            &[],
        );
        let colored = render(&pass, &rerun(), true);
        assert_eq!(
            colored.lines().next(),
            Some(
                "\u{1b}[1;32mPASS\u{1b}[0m  the 5xx rate of the candidate rose within the allowance"
            )
        );
        assert_eq!(colored.matches('\u{1b}').count(), 2);
        let regression = render(&regression(), &rerun(), true);
        assert!(regression.starts_with("\u{1b}[1;31mREGRESSION\u{1b}[0m  "));
        let inconclusive = compare_report(
            Verdict::Inconclusive {
                reason: InconclusiveReason::InsufficientSpans,
            },
            tally(NEWER, 37, 0),
            &[],
        );
        assert!(
            render(&inconclusive, &rerun(), true)
                .starts_with("\u{1b}[1;33mINCONCLUSIVE\u{1b}[0m  ")
        );
    }

    #[test]
    fn a_pass_without_a_rise_says_so_and_a_fall_has_no_plus() {
        let report = compare_report(
            Verdict::Pass {
                delta_pp: -0.25,
                resolution: resolution(&[]),
            },
            tally(NEWER, 200, 1),
            &[],
        );
        let text = render(&report, &rerun(), false);
        assert!(
            text.starts_with("PASS  the 5xx rate of the candidate did not rise\n"),
            "{text}"
        );
        assert!(text.contains("\n  difference  -0.25 pp\n"), "{text}");
        assert!(!text.contains("next"), "{text}");
    }

    #[test]
    fn an_inconclusive_run_names_each_short_side_and_suggests_doctor() {
        let report = report::verdict(
            &Verdict::Inconclusive {
                reason: InconclusiveReason::InsufficientSpans,
            },
            &tally(OLDER, 12, 0),
            &tally(NEWER, 0, 0),
            &[],
            NonZeroU64::new(100).unwrap(),
            "5".parse().unwrap(),
        );
        assert_eq!(
            render(&report, &rerun(), false),
            lines(&[
                "INCONCLUSIVE  fewer spans than expected: the baseline has 12 and the candidate has 0 of 100",
                "",
                "  revision    requests  5xx   rate",
                "  64b8d95f77        12    0  0.00%  baseline",
                "  75bc9649b6         0    0      -  candidate",
                "",
                "  allowed   5 pp",
                "  expected  100 spans per revision",
                "",
                "next",
                "  revgate doctor --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout' --imbh-url http://imbh:4318",
            ])
        );
    }

    fn two_summaries() -> Vec<RevisionSummary> {
        vec![
            summary(OLDER, 100, 0, 1_795_920_847_224_467_000),
            summary(NEWER, 64, 10, 1_795_920_907_000_000_000),
        ]
    }

    #[test]
    fn revisions_are_a_table_oldest_first_and_the_last_two_fill_compare() {
        let mut three = vec![summary("5d4f8c7b9a", 3, 0, 1_795_920_000_000_000_000)];
        three.extend(two_summaries());
        assert_eq!(
            render(&report::revisions(&three), &rerun(), false),
            lines(&[
                "OK  3 revisions served spans, oldest first",
                "",
                "  revision    requests  5xx    rate  first seen                      last seen",
                "  5d4f8c7b9a         3    0   0.00%  2026-11-29T02:40:00.000000000Z  2026-11-29T02:40:02.500000000Z",
                "  64b8d95f77       100    0   0.00%  2026-11-29T02:54:07.224467000Z  2026-11-29T02:54:09.724467000Z",
                "  75bc9649b6        64   10  15.62%  2026-11-29T02:55:07.000000000Z  2026-11-29T02:55:09.500000000Z",
                "",
                "next",
                "  revgate compare --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout' --baseline 64b8d95f77 --candidate 75bc9649b6 --expected-per-revision 64 --imbh-url http://imbh:4318",
            ])
        );
    }

    #[test]
    fn without_the_run_and_the_route_compare_names_the_flags_it_still_needs() {
        let rerun = Rerun {
            run_id: None,
            route: None,
            ..rerun()
        };
        let text = render(&report::revisions(&two_summaries()), &rerun, false);
        assert!(
            text.ends_with(
                "next\n  revgate compare --namespace demo --deployment checkout --baseline 64b8d95f77 --candidate 75bc9649b6 --imbh-url http://imbh:4318\n    add --run-id, --route, and --expected-per-revision"
            ),
            "{text}"
        );
        let only_run = Rerun {
            route: None,
            ..super::tests::rerun()
        };
        let text = render(&report::revisions(&two_summaries()), &only_run, false);
        assert!(
            text.ends_with("\n    add --route and --expected-per-revision"),
            "{text}"
        );
    }

    #[test]
    fn one_revision_suggests_nothing_and_none_suggests_doctor() {
        let one = render(&report::revisions(&two_summaries()[..1]), &rerun(), false);
        assert!(
            one.starts_with("OK  1 revision served spans, oldest first\n"),
            "{one}"
        );
        assert!(!one.contains("next"), "{one}");
        assert_eq!(
            render(&report::revisions(&[]), &rerun(), false),
            lines(&[
                "OK  no revision served a matching span",
                "",
                "next",
                "  revgate doctor --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout' --imbh-url http://imbh:4318",
            ])
        );
    }

    fn replica_set(revision: u64, replicas: u32, ready_replicas: u32) -> ReplicaSetState {
        ReplicaSetState {
            revision: NonZeroU64::new(revision).unwrap(),
            replicas,
            ready_replicas,
        }
    }

    #[test]
    fn the_cluster_mode_adds_the_replica_sets_and_those_without_spans() {
        let mut summaries = two_summaries().into_iter();
        let view = ClusterView {
            revisions: vec![
                ClusterSummary {
                    summary: summaries.next().unwrap(),
                    replica_set: Some(replica_set(4, 2, 1)),
                },
                ClusterSummary {
                    summary: summaries.next().unwrap(),
                    replica_set: None,
                },
            ],
            without_spans: vec![ClusterRevision {
                revision: "5d4f8c7b9a".parse().unwrap(),
                replica_set: replica_set(13, 3, 0),
            }],
        };
        assert_eq!(
            render(&report::cluster_revisions(&view), &Rerun::default(), false),
            lines(&[
                "OK  2 revisions served spans, oldest first",
                "",
                "  revision    requests  5xx    rate  first seen                      last seen                       replica set  ready",
                "  64b8d95f77       100    0   0.00%  2026-11-29T02:54:07.224467000Z  2026-11-29T02:54:09.724467000Z            4    1/2",
                "  75bc9649b6        64   10  15.62%  2026-11-29T02:55:07.000000000Z  2026-11-29T02:55:09.500000000Z         gone",
                "",
                "  without spans",
                "    revision    replica set  ready",
                "    5d4f8c7b9a           13    0/3",
                "",
                "next",
                "  revgate compare --baseline 64b8d95f77 --candidate 75bc9649b6",
                "    add --namespace, --deployment, --run-id, --route, and --expected-per-revision",
            ])
        );
        let empty = ClusterView {
            revisions: Vec::new(),
            without_spans: Vec::new(),
        };
        assert_eq!(
            render(&report::cluster_revisions(&empty), &Rerun::default(), false),
            lines(&[
                "OK  no revision served a matching span",
                "",
                "next",
                "  revgate doctor",
                "    add --namespace and --deployment",
            ])
        );
    }

    #[test]
    fn a_failed_check_says_what_to_fix_and_names_its_traces() {
        let diagnosis = Diagnosis {
            spans: 102,
            truncated: true,
            checks: vec![
                CheckResult {
                    check: Check::RevisionHash,
                    failing: 51,
                    examples: vec![
                        TRACE.parse().unwrap(),
                        "1eb12c8ba6e46486ebf886a21d6887a7".parse().unwrap(),
                    ],
                },
                CheckResult {
                    check: Check::RunId,
                    failing: 0,
                    examples: Vec::new(),
                },
                CheckResult {
                    check: Check::StatusCode,
                    failing: 1,
                    examples: vec!["0000000000000000000000000000000a".parse().unwrap()],
                },
                CheckResult {
                    check: Check::SpanName,
                    failing: 2,
                    examples: Vec::new(),
                },
            ],
        };
        assert_eq!(
            render(
                &report::doctor(&diagnosis, &AttributeNames::default()),
                &rerun(),
                false
            ),
            lines(&[
                "CHECKS FAILED  3 of 5 checks failed",
                "  doctor read only the latest spans: more spans matched",
                "",
                "  ok      spans_found    102 spans",
                "  failed  revision_hash  51 failing",
                "          fix     set the resource attribute k8s.pod.label.pod-template-hash to the pod-template-hash label of the Pod with the k8s_attributes processor of the Collector, or name the attribute that holds the revision with --revision-attribute",
                "          traces  4bf92f3577b34da6a3ce929d0e0e4736",
                "                  1eb12c8ba6e46486ebf886a21d6887a7",
                "  ok      run_id         0 failing",
                "  failed  status_code    1 failing",
                "          fix     set http.response.status_code to a whole number from 100 to 599, or name the attribute that holds the status with --status-attribute, such as http.status_code of the older HTTP conventions",
                "          traces  0000000000000000000000000000000a",
                "  failed  span_name      2 failing",
                "          fix     name each SERVER span {method} {route}, such as GET /checkout",
                "",
                "next",
                "  revgate trace 4bf92f3577b34da6a3ce929d0e0e4736 --imbh-url http://imbh:4318",
            ])
        );
        let run_id = Diagnosis {
            spans: 1,
            truncated: false,
            checks: vec![CheckResult {
                check: Check::RunId,
                failing: 1,
                examples: Vec::new(),
            }],
        };
        let text = render(
            &report::doctor(&run_id, &AttributeNames::default()),
            &rerun(),
            false,
        );
        assert!(
            text.contains("\n          fix     copy the x-revgate-run-id header of each request to the string attribute revgate.run_id, with the transform processor of the Collector from the captured header http.request.header.x-revgate-run-id, or name the string attribute that holds the run ID with --run-id-attribute"),
            "{text}"
        );
        assert!(!text.contains("next"), "{text}");
    }

    #[test]
    fn no_span_fails_the_first_check_and_a_passing_doctor_suggests_revisions() {
        let none = Diagnosis {
            spans: 0,
            truncated: false,
            checks: Vec::new(),
        };
        assert_eq!(
            render(
                &report::doctor(&none, &AttributeNames::default()),
                &rerun(),
                true
            ),
            lines(&[
                "\u{1b}[1;31mCHECKS FAILED\u{1b}[0m  1 of 1 check failed",
                "",
                "  \u{1b}[1;31mfailed\u{1b}[0m  spans_found  0 spans",
                "          fix     no SERVER span matched: check --namespace, --deployment, and --route, that the app exports its spans, and that the k8s_attributes processor of the Collector sets k8s.namespace.name and k8s.deployment.name",
            ])
        );
        let passing = Diagnosis {
            spans: 1,
            truncated: false,
            checks: vec![CheckResult {
                check: Check::SpanName,
                failing: 0,
                examples: Vec::new(),
            }],
        };
        assert_eq!(
            render(
                &report::doctor(&passing, &AttributeNames::default()),
                &rerun(),
                true
            ),
            lines(&[
                "\u{1b}[1;32mOK\u{1b}[0m  every check passed in 1 span",
                "",
                "  \u{1b}[1;32mok\u{1b}[0m  spans_found  1 span",
                "  \u{1b}[1;32mok\u{1b}[0m  span_name    0 failing",
                "",
                "next",
                "  revgate revisions --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout' --imbh-url http://imbh:4318",
            ])
        );
    }

    fn trace_report() -> Report {
        report::trace(&TraceView::from_spans(
            TRACE.parse().unwrap(),
            vec![
                TraceSpan {
                    kind: SpanKind::Server,
                    status: SpanStatus::Error,
                    http_status: Some(HttpStatus::try_from(500).unwrap()),
                    revision: Some(NEWER.parse().unwrap()),
                    status_message: Some("injected failure".to_owned()),
                    duration_ns: 2_500_000,
                    ..span("0000000000000001", None, "GET /checkout")
                },
                TraceSpan {
                    exceptions: vec![
                        Exception {
                            type_name: Some("InjectedFailure".to_owned()),
                            message: Some("boom".to_owned()),
                        },
                        Exception {
                            type_name: None,
                            message: Some("again".to_owned()),
                        },
                        Exception {
                            type_name: Some("Timeout".to_owned()),
                            message: None,
                        },
                        Exception {
                            type_name: None,
                            message: None,
                        },
                    ],
                    status: SpanStatus::Ok,
                    http_status: Some(HttpStatus::try_from(404).unwrap()),
                    start_time: Timestamp::from_unix_nanos(1_795_923_924_449_006_001),
                    ..span("0000000000000002", Some("0000000000000001"), "charge")
                },
                TraceSpan {
                    service: None,
                    duration_ns: 999,
                    start_time: Timestamp::from_unix_nanos(1_795_923_924_449_006_002),
                    ..span("0000000000000003", Some("0000000000000002"), "db")
                },
                TraceSpan {
                    duration_ns: 3_000_000_000,
                    start_time: Timestamp::from_unix_nanos(1_795_923_924_449_006_003),
                    ..span("0000000000000004", Some("0000000000000001"), "render")
                },
                TraceSpan {
                    start_time: Timestamp::from_unix_nanos(1_795_923_924_449_006_004),
                    ..span("0000000000000005", Some("00000000000000ff"), "orphan")
                },
            ],
        ))
    }

    #[test]
    fn a_trace_is_a_tree_by_parent_with_its_messages_and_exceptions() {
        assert_eq!(
            render(&trace_report(), &rerun(), false),
            lines(&[
                "OK  trace 4bf92f3577b34da6a3ce929d0e0e4736, 5 spans",
                "",
                "  GET /checkout  server  checkout  2.5 ms  error  HTTP 500  revision 75bc9649b6",
                "  │   message    injected failure",
                "  ├── charge  internal  checkout  31.8 µs  ok  HTTP 404",
                "  │   │   exception  InjectedFailure: boom",
                "  │   │   exception  again",
                "  │   │   exception  Timeout",
                "  │   │   exception",
                "  │   └── db  internal  999 ns  unset",
                "  └── render  internal  checkout  3.00 s  unset",
                "  orphan  internal  checkout  31.8 µs  unset",
            ])
        );
        let colored = render(&trace_report(), &rerun(), true);
        assert!(
            colored
                .contains("  \u{1b}[1;31merror\u{1b}[0m  \u{1b}[1;31mHTTP 500\u{1b}[0m  revision"),
            "{colored}"
        );
        assert!(colored.contains("  ok  HTTP 404\n"), "{colored}");
    }

    #[test]
    fn spans_in_a_cycle_of_parents_are_each_drawn_once() {
        let report = report::trace(&TraceView::from_spans(
            TRACE.parse().unwrap(),
            vec![
                span("0000000000000001", Some("0000000000000002"), "a"),
                TraceSpan {
                    start_time: Timestamp::from_unix_nanos(1_795_923_924_449_006_001),
                    ..span("0000000000000002", Some("0000000000000001"), "b")
                },
                TraceSpan {
                    start_time: Timestamp::from_unix_nanos(1_795_923_924_449_006_002),
                    ..span("0000000000000003", Some("0000000000000003"), "c")
                },
            ],
        ));
        assert_eq!(
            render(&report, &rerun(), false),
            lines(&[
                "OK  trace 4bf92f3577b34da6a3ce929d0e0e4736, 3 spans",
                "",
                "  a  internal  checkout  31.8 µs  unset",
                "  └── b  internal  checkout  31.8 µs  unset",
                "  c  internal  checkout  31.8 µs  unset",
            ])
        );
    }

    #[test]
    fn a_truncated_trace_says_so_and_counts_the_spans_it_shows() {
        let spans = (0..70)
            .map(|i| TraceSpan {
                start_time: Timestamp::from_unix_nanos(i),
                ..span(&format!("{:016x}", i + 1), None, "s")
            })
            .collect();
        let text = render(
            &report::trace(&TraceView::from_spans(TRACE.parse().unwrap(), spans)),
            &rerun(),
            false,
        );
        assert!(
            text.starts_with(&format!(
                "OK  trace {TRACE}, 64 of 70 spans\n  some spans, exceptions, or texts were left out or cut\n\n"
            )),
            "{text}"
        );
        let one = render(
            &report::trace(&TraceView::from_spans(
                TRACE.parse().unwrap(),
                vec![span("0000000000000001", None, "s")],
            )),
            &rerun(),
            false,
        );
        assert!(
            one.starts_with(&format!("OK  trace {TRACE}, 1 span\n\n")),
            "{one}"
        );
    }

    #[test]
    fn a_trace_that_is_not_found_says_so() {
        let report = report::trace(&TraceView::from_spans(TRACE.parse().unwrap(), Vec::new()));
        assert_eq!(
            render(&report, &rerun(), true),
            lines(&[
                "\u{1b}[1;31mNOT FOUND\u{1b}[0m  the trace store holds no span of trace 4bf92f3577b34da6a3ce929d0e0e4736",
                "",
                "  the app may not have exported the trace yet, or the ID names no trace",
            ])
        );
    }

    #[test]
    fn send_shows_the_counts_the_statuses_of_each_revision_and_the_evidence() {
        let tally = SendTally {
            requested: 100,
            sent: 99,
            answered: 98,
            truncated: true,
            first_error: Some("io: Connection refused".to_owned()),
            revisions: vec![
                RevisionAnswers {
                    revision: Some(NEWER.parse().unwrap()),
                    answered: 36,
                    statuses: BTreeMap::from([(500, 36)]),
                    evidence: vec![evidence(TRACE, 500)],
                },
                RevisionAnswers {
                    revision: None,
                    answered: 62,
                    statuses: BTreeMap::from([(200, 60), (302, 2)]),
                    evidence: vec![evidence("1eb12c8ba6e46486ebf886a21d6887a7", 502)],
                },
            ],
        };
        assert_eq!(
            render(
                &report::send(&"smoke-42".parse().unwrap(), &tally),
                &rerun(),
                true
            ),
            lines(&[
                "\u{1b}[1;33mINCOMPLETE\u{1b}[0m  98 of 100 requests answered",
                "",
                "  run        smoke-42",
                "  requested  100",
                "  sent       99",
                "  answered   98",
                "  error      io: Connection refused",
                "",
                "  revision    answered  statuses",
                "  75bc9649b6        36  500: 36",
                "  none              62  200: 60, 302: 2",
                "  more revisions answered than the list holds",
                "",
                "  evidence",
                "    4bf92f3577b34da6a3ce929d0e0e4736  HTTP 500  75bc9649b6",
                "    1eb12c8ba6e46486ebf886a21d6887a7  HTTP 502  none",
                "",
                "next",
                "  revgate revisions --run-id smoke-42",
                "    add --namespace and --deployment",
            ])
        );
        let empty = SendTally {
            requested: 1,
            sent: 0,
            answered: 0,
            truncated: false,
            first_error: None,
            revisions: Vec::new(),
        };
        let text = render(
            &report::send(&"r".parse().unwrap(), &empty),
            &rerun(),
            false,
        );
        assert!(
            text.starts_with("INCOMPLETE  0 of 1 request answered\n"),
            "{text}"
        );
        assert!(
            text.contains("\n  error      the timeout ran out after sending 0 of 1 requests\n"),
            "{text}"
        );
        assert!(
            !text.contains("evidence") && !text.contains("statuses"),
            "{text}"
        );
    }

    #[test]
    fn a_failure_shows_its_error_and_which_system_failed() {
        assert_eq!(
            render(
                &report::query_failed("IMBH answered HTTP 500"),
                &rerun(),
                false
            ),
            lines(&[
                "QUERY FAILED  the query to the trace store failed",
                "",
                "  error  IMBH answered HTTP 500",
            ])
        );
        assert_eq!(
            render(&report::cluster_failed("forbidden"), &rerun(), true),
            lines(&[
                "\u{1b}[1;31mCLUSTER FAILED\u{1b}[0m  revgate could not read the Deployment from the Kubernetes API",
                "",
                "  error  forbidden",
            ])
        );
    }

    #[test]
    fn a_value_with_a_control_character_reaches_the_text_replaced() {
        let text = render(
            &report::query_failed("a\u{1b}]8;;x\u{7}b\nc\u{202e}d"),
            &rerun(),
            false,
        );
        assert!(
            text.ends_with("  error  a\u{fffd}]8;;x\u{fffd}b\u{fffd}c\u{fffd}d"),
            "{text}"
        );
    }

    #[test]
    fn a_store_flag_without_its_value_is_left_for_the_reader_to_add() {
        let rerun = Rerun {
            store: vec![
                StoreFlag {
                    flag: "--store",
                    value: Some("clickhouse".to_owned()),
                },
                StoreFlag {
                    flag: "--imbh-url",
                    value: None,
                },
                StoreFlag {
                    flag: "--clickhouse-ca-file",
                    value: Some("/etc/ca dir/it's.pem".to_owned()),
                },
            ],
            ..Rerun::default()
        };
        let text = render(&regression(), &rerun, false);
        assert!(
            text.ends_with(&format!(
                "next\n  revgate trace {TRACE} --store clickhouse --clickhouse-ca-file '/etc/ca dir/it'\\''s.pem'\n    add --imbh-url"
            )),
            "{text}"
        );
    }

    #[test]
    fn a_difference_shows_every_digit_only_when_two_decimals_would_misorder_it() {
        assert_eq!(difference(6.0, 1.0), "+6");
        assert_eq!(difference(0.126, 1.0), "+0.13");
        assert_eq!(difference(5.000000001, 5.0), "+5.000000001");
        assert_eq!(difference(5.0, 5.0), "+5");
        assert_eq!(difference(2.1249, 2.1245), "+2.1249");
        assert_eq!(difference(-0.001, 0.0), "-0.001");
        assert_eq!(difference(0.0, 0.0), "0");
        assert_eq!(difference(-0.0001, 5.0), "0");
    }

    #[test]
    fn a_duration_is_shown_in_the_largest_unit_below_it() {
        assert_eq!(duration(0), "0 ns");
        assert_eq!(duration(999), "999 ns");
        assert_eq!(duration(1_000), "1.0 µs");
        assert_eq!(duration(999_949), "999.9 µs");
        assert_eq!(duration(1_000_000), "1.0 ms");
        assert_eq!(duration(999_949_999), "999.9 ms");
        assert_eq!(duration(1_000_000_000), "1.00 s");
    }

    #[test]
    fn a_word_is_quoted_unless_the_shell_reads_it_as_it_is() {
        assert_eq!(quote("http://h:1/p?a=b"), "'http://h:1/p?a=b'");
        assert_eq!(quote("smoke-42_a.b,c+d@e%f=g"), "smoke-42_a.b,c+d@e%f=g");
        assert_eq!(quote(""), "''");
        assert_eq!(quote("GET /checkout"), "'GET /checkout'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote("$HOME"), "'$HOME'");
    }

    #[test]
    fn markdown_puts_the_status_in_bold_over_the_text_without_color_in_a_code_fence() {
        let report = trace_report();
        let text = render(&report, &rerun(), false);
        assert_eq!(
            markdown(&report, &rerun()),
            format!("**OK**\n\n```text\n{text}\n```")
        );
        let failed = report::query_failed("imbhd answered 503");
        let text = render(&failed, &rerun(), false);
        assert_eq!(
            markdown(&failed, &rerun()),
            format!("**QUERY FAILED**\n\n```text\n{text}\n```")
        );
    }

    #[test]
    fn the_fence_is_longer_than_every_run_of_backticks_in_the_text() {
        let failed = report::query_failed("a ```` b ` c");
        let text = render(&failed, &rerun(), false);
        assert_eq!(
            markdown(&failed, &rerun()),
            format!("**QUERY FAILED**\n\n`````text\n{text}\n`````")
        );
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

    use super::*;
    use crate::domain::Timestamp;
    use crate::report;
    use crate::trace::TraceView;
    use crate::trace::spans::{span, trace_spans};

    fn config() -> Config {
        Config {
            failure_persistence: None,
            ..Config::default()
        }
    }

    fn is_hidden(c: char) -> bool {
        (c.is_control() && c != '\n')
            || matches!(
                c,
                '\u{061c}'
                    | '\u{200e}'
                    | '\u{200f}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}'
            )
    }

    fn without_color(text: &str) -> String {
        ["\u{1b}[1;32m", "\u{1b}[1;31m", "\u{1b}[1;33m", "\u{1b}[0m"]
            .iter()
            .fold(text.to_owned(), |text, code| text.replace(code, ""))
    }

    /// Reads one word as a POSIX shell does: plain characters, or single-quoted parts
    /// joined by `\'`.
    fn shell_word(word: &str) -> Option<String> {
        let mut out = String::new();
        let mut chars = word.chars();
        while let Some(c) = chars.next() {
            match c {
                '\'' => loop {
                    match chars.next()? {
                        '\'' => break,
                        c => out.push(c),
                    }
                },
                '\\' => out.push(chars.next()?),
                c if c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c) => out.push(c),
                _ => return None,
            }
        }
        Some(out)
    }

    fn hostile_text() -> impl Strategy<Value = String> {
        proptest::collection::vec(
            prop_oneof![
                any::<char>(),
                proptest::char::range('\u{0}', '\u{9f}'),
                proptest::char::range('\u{200e}', '\u{2069}'),
                Just('\u{061c}'),
            ],
            0..40,
        )
        .prop_map(String::from_iter)
    }

    fn rerun() -> impl Strategy<Value = Rerun> {
        (
            proptest::collection::vec(proptest::option::of(hostile_text()), 0..3),
            proptest::option::of(hostile_text()),
        )
            .prop_map(|(values, route)| Rerun {
                store: values
                    .into_iter()
                    .map(|value| StoreFlag {
                        flag: "--imbh-url",
                        value,
                    })
                    .collect(),
                route: route.and_then(|r| r.parse().ok()),
                ..Rerun::default()
            })
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn a_quoted_word_reads_back_as_the_word(word in any::<String>()) {
            prop_assert_eq!(shell_word(&quote(&word)), Some(word));
        }

        #[test]
        fn the_shown_difference_compares_with_the_allowance_as_the_difference_does(
            delta in prop_oneof![
                -200.0f64..200.0,
                proptest::num::f64::POSITIVE
                    | proptest::num::f64::NEGATIVE
                    | proptest::num::f64::NORMAL
                    | proptest::num::f64::SUBNORMAL
                    | proptest::num::f64::ZERO
            ],
            allowed in prop_oneof![0.0f64..100.0, (0u64..10_000).prop_map(|n| n as f64 / 100.0)],
            near in any::<bool>(),
        ) {
            let delta = if near { allowed + delta / 1e6 } else { delta };
            let shown = difference(delta, allowed);
            let value: f64 = shown.trim_start_matches('+').parse().unwrap();
            prop_assert_eq!(value.partial_cmp(&allowed), delta.partial_cmp(&allowed), "{}", shown);
            let spacing = delta.abs() * f64::EPSILON;
            prop_assert!((value - delta).abs() <= 0.005 + spacing, "{} for {}", shown, delta);
            prop_assert_eq!(shown.starts_with('+'), delta > 0.0);
        }

        #[test]
        fn a_shown_resolution_keeps_two_significant_digits(
            value in prop_oneof![Just(100.0 / u64::MAX as f64), 1e-18f64..100.0, Just(100.0)],
        ) {
            let shown = step(value);
            let read: f64 = shown.parse().unwrap();
            prop_assert!(read > 0.0, "{} for {}", shown, value);
            prop_assert!((read - value).abs() <= value * 0.05, "{} for {}", shown, value);
        }

        #[test]
        fn a_compare_report_shows_each_warning_on_a_line_and_color_adds_only_its_codes(
            baseline in prop_oneof![1u64..=30, 1u64..=20_000].prop_flat_map(|n| (Just(n), 0..=n)),
            candidate in prop_oneof![1u64..=30, 1u64..=20_000].prop_flat_map(|n| (Just(n), 0..=n)),
            allowance in (0u32..=2).prop_flat_map(|digits| (0..=12 * 10u64.pow(digits + 1), Just(digits))),
        ) {
            let tally = |revision: &str, (observed, http_5xx): (u64, u64)| crate::domain::RevisionTally {
                revision: revision.parse().unwrap(),
                observed,
                http_5xx,
            };
            let (baseline, candidate) = (tally("base", baseline), tally("cand", candidate));
            let expected = std::num::NonZeroU64::new(1).unwrap();
            let allowance = crate::domain::allowances::text(allowance).parse().unwrap();
            let verdict = crate::verdict::judge(&baseline, &candidate, expected, allowance);
            let report = report::verdict(&verdict, &baseline, &candidate, &[], expected, allowance);
            let plain = render(&report, &Rerun::default(), false);
            let colored = render(&report, &Rerun::default(), true);
            prop_assert_eq!(without_color(&colored), plain.clone());
            let json = serde_json::to_value(&report.output).unwrap();
            let warned = |name: &str| json["warnings"].as_array().unwrap().iter().any(|w| w == name);
            let below = "  warning  the allowance is below the resolution: one failed request decides the verdict";
            let chance = "  warning  the allowance is inside the interval: chance alone can decide the verdict at these counts";
            prop_assert_eq!(plain.lines().any(|l| l == below), warned("allowance_below_resolution"));
            prop_assert_eq!(plain.lines().any(|l| l == chance), warned("allowance_within_chance"));
            prop_assert_eq!(plain.matches("warning").count(), json["warnings"].as_array().unwrap().len());
        }

        #[test]
        fn no_text_that_the_app_wrote_closes_the_code_fence_of_the_markdown(
            spans in trace_spans(70),
            error in prop_oneof![hostile_text(), "[`a\n ]{0,40}"],
            rerun in rerun(),
        ) {
            let trace = report::trace(&TraceView::from_spans(
                "0123456789abcdef0123456789abcdef".parse().unwrap(),
                spans,
            ));
            for report in [trace, report::query_failed(&error), report::cluster_failed(&error)] {
                let plain = render(&report, &rerun, false);
                let shown = markdown(&report, &rerun);
                let mut lines = shown.lines();
                let status = lines.next().unwrap();
                prop_assert_eq!(status, format!("**{}**", status_word(report.status)));
                prop_assert_eq!(lines.next(), Some(""));
                let open = lines.next().unwrap();
                let fence = open.strip_suffix("text").unwrap();
                prop_assert!(fence.len() >= 3 && fence.chars().all(|c| c == '`'), "{:?}", open);
                prop_assert!(!plain.contains(fence), "{:?} in {:?}", fence, plain);
                prop_assert_eq!(&shown, &format!("{status}\n\n{open}\n{plain}\n{fence}"));
            }
        }

        #[test]
        fn no_text_that_the_app_wrote_brings_a_hidden_character_and_color_adds_only_its_codes(
            spans in trace_spans(70),
            error in hostile_text(),
            rerun in rerun(),
        ) {
            let trace = report::trace(&TraceView::from_spans(
                "0123456789abcdef0123456789abcdef".parse().unwrap(),
                spans,
            ));
            for report in [trace, report::query_failed(&error), report::cluster_failed(&error)] {
                let plain = render(&report, &rerun, false);
                let colored = render(&report, &rerun, true);
                prop_assert!(!plain.chars().any(is_hidden), "{:?}", plain);
                prop_assert_eq!(without_color(&colored), plain);
            }
        }

        #[test]
        fn every_span_of_the_view_is_drawn_once(
            parents in proptest::collection::vec(proptest::option::of(0u16..40), 1..40),
        ) {
            let spans = parents
                .iter()
                .enumerate()
                .map(|(index, parent)| {
                    let mut span = span(index as u16, index as i64);
                    span.name = format!("n{index}");
                    span.parent_span_id = parent.map(|p| format!("{p:016x}").parse().unwrap());
                    span.start_time = Timestamp::from_unix_nanos(index as i64);
                    span
                })
                .collect();
            let text = render(
                &report::trace(&TraceView::from_spans(
                    "0123456789abcdef0123456789abcdef".parse().unwrap(),
                    spans,
                )),
                &Rerun::default(),
                false,
            );
            let drawn: Vec<&str> = text
                .lines()
                .skip(2)
                .filter_map(|line| line.trim_start_matches([' ', '│', '├', '└', '─']).split("  ").next())
                .collect();
            let mut want: Vec<String> = (0..parents.len()).map(|i| format!("n{i}")).collect();
            let mut got: Vec<String> = drawn.iter().map(|s| (*s).to_owned()).collect();
            want.sort();
            got.sort();
            prop_assert_eq!(got, want, "{}", text);
        }
    }
}
