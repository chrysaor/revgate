use std::cmp::Ordering;
use std::num::NonZeroU64;

use crate::domain::Percentage;
use crate::domain::{
    Durations, HttpStatus, MaxDeltaPp, MaxP95IncreasePct, RevisionTally, Route, RouteObservation,
    ServerSpan, TraceId,
};

pub const MAX_EVIDENCE: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub trace_id: TraceId,
    pub http_status: HttpStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InconclusiveReason {
    InsufficientSpans,
}

/// A reason to doubt a verdict that the counts of the run give. A warning never changes the
/// verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Warning {
    /// The allowance is smaller than the change that one failed candidate span makes.
    AllowanceBelowResolution,
    /// The 95% interval of the difference holds a difference that passes and one that is a
    /// regression.
    AllowanceWithinChance,
    /// A revision has fewer than `P95_SPANS` spans without a 5xx, so its p95 may be its
    /// largest duration and lie below the p95 of the revision.
    FewSpansForP95,
}

/// The fewest durations whose largest one bounds the p95 from above with 97.5% confidence:
/// the smallest `n` with `0.95^n <= 0.025`.
pub const P95_SPANS: usize = 72;

/// What the counts of a compared run can tell apart.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolution {
    /// The change of `delta_pp` that one more failed candidate span makes: `100 / observed`.
    pub per_failure_pp: f64,
    /// The 95% Agresti-Caffo interval of the difference, in percentage points, cut to -100
    /// and 100.
    pub interval_pp: (f64, f64),
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Pass {
        delta_pp: f64,
        resolution: Resolution,
    },
    Regression {
        delta_pp: f64,
        resolution: Resolution,
    },
    Inconclusive {
        reason: InconclusiveReason,
    },
}

/// The kinds of verdict from best to worst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Pass,
    Inconclusive,
    Regression,
}

impl Verdict {
    pub fn kind(&self) -> Kind {
        match self {
            Verdict::Pass { .. } => Kind::Pass,
            Verdict::Regression { .. } => Kind::Regression,
            Verdict::Inconclusive { .. } => Kind::Inconclusive,
        }
    }
}

/// The worst of some kinds, so one regression makes a run a regression, and otherwise one
/// inconclusive check or route makes it inconclusive. No kind is a pass.
pub fn worst(kinds: impl IntoIterator<Item = Kind>) -> Kind {
    kinds.into_iter().fold(Kind::Pass, Kind::max)
}

/// The p95 latency of the spans without a 5xx of each revision, in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct P95s {
    pub baseline_ns: u64,
    pub candidate_ns: u64,
}

/// The judgment of the p95 latency of one route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Latency {
    Pass(P95s),
    Regression(P95s),
    /// A revision has no span without a 5xx, so it has no p95.
    Inconclusive {
        baseline_p95_ns: Option<u64>,
        candidate_p95_ns: Option<u64>,
    },
}

impl Latency {
    pub fn kind(&self) -> Kind {
        match self {
            Latency::Pass(_) => Kind::Pass,
            Latency::Regression(_) => Kind::Regression,
            Latency::Inconclusive { .. } => Kind::Inconclusive,
        }
    }
}

/// A check that a route can fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Http5xxRate,
    P95Latency,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Policy {
    pub ceiling: Option<Percentage>,
    pub both: bool,
    pub strict: bool,
    pub incomplete_probes: bool,
}

#[derive(Debug, Clone)]
pub struct Assessment {
    pub rate_kind: Kind,
    pub percentiles: Vec<PercentileCheck>,
    pub incomplete_probes: bool,
    pub kind: Kind,
    pub relative: Kind,
    pub ceiling_pct: Option<f64>,
    pub confidence: Option<Confidence>,
    pub baseline: &'static str,
    pub candidate: &'static str,
}

#[derive(Clone, Debug)]
pub struct Confidence {
    pub delta_upper_pp: Option<f64>,
    pub baseline_upper_pct: Option<f64>,
    pub candidate_upper_pct: Option<f64>,
    pub reason: &'static str,
}

pub const EXACT_MAX: u64 = 64;

fn upper_pct(t: &RevisionTally) -> f64 {
    let n = t.observed as f64;
    let k = t.http_5xx;
    if k == t.observed {
        return 100.0;
    }
    if k == 0 {
        return -100.0 * (0.05_f64.ln() / n).exp_m1();
    }
    if k > EXACT_MAX {
        return 100.0 * (k as f64 / n + (20_f64.ln() / (2.0 * n)).sqrt()).min(1.0);
    }
    invert_lower_tail(|p| {
        let mut term = (n * (-p).ln_1p()).exp();
        let mut sum = term;
        for i in 1..=k {
            term *= ((t.observed - i + 1) as f64 / i as f64) * (p / (1.0 - p));
            sum += term;
        }
        sum
    }) * 100.0
}

fn invert_lower_tail(mut tail: impl FnMut(f64) -> f64) -> f64 {
    let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
    for _ in 0..128 {
        let p = (lo + hi) * 0.5;
        if p == lo || p == hi {
            break;
        }
        if tail(p) > 0.05 {
            lo = p;
        } else {
            hi = p;
        }
    }
    hi
}

#[derive(Clone, Copy, Debug)]
pub struct Percentiles {
    pub p95: Option<(MaxP95IncreasePct, bool)>,
    pub p99: Option<(MaxP95IncreasePct, bool)>,
}

#[derive(Clone, Debug)]
pub struct PercentileCheck {
    pub percentile: u8,
    pub required: bool,
    pub limit: MaxP95IncreasePct,
    pub baseline_count: u64,
    pub candidate_count: u64,
    pub baseline_bounds_ms: Option<[u64; 2]>,
    pub candidate_bounds_ms: Option<[u64; 2]>,
    pub baseline_ns: Option<u64>,
    pub candidate_ns: Option<u64>,
    pub kind: Kind,
    pub reason: &'static str,
}

fn bucket_bounds(
    histogram: &crate::domain::Histogram,
    count: u64,
    percentile: u8,
) -> Option<[u64; 2]> {
    let rank = (u128::from(count) * u128::from(percentile)).div_ceil(100);
    let mut lower = 0;
    for (&upper, &cumulative) in histogram {
        if u128::from(cumulative) >= rank {
            return (upper != u64::MAX).then_some([lower, upper]);
        }
        lower = upper;
    }
    None
}

impl Percentiles {
    fn limits(self) -> impl Iterator<Item = (u8, usize, MaxP95IncreasePct, bool)> {
        [(95, P95_SPANS, self.p95), (99, 368, self.p99)]
            .into_iter()
            .filter_map(|(p, f, selected)| {
                selected.map(|(limit, required)| (p, f, limit, required))
            })
    }

    pub fn live(
        self,
        obs: &crate::domain::Observation,
        expected: NonZeroU64,
        pair: &crate::domain::HistogramPair,
    ) -> Vec<PercentileCheck> {
        let populations = obs.baseline.populations(&obs.candidate);
        let (baseline_count, candidate_count) = populations.unwrap_or_default();
        self.limits()
            .map(|(percentile, floor, limit, required)| {
                let mut result = PercentileCheck {
                    percentile,
                    required,
                    limit,
                    baseline_count,
                    candidate_count,
                    baseline_ns: None,
                    candidate_ns: None,
                    baseline_bounds_ms: None,
                    candidate_bounds_ms: None,
                    kind: Kind::Inconclusive,
                    reason: "insufficient_samples",
                };
                if populations.is_none() {
                    result.reason = "incomplete_population";
                    return result;
                }
                let (base, cand) = match pair {
                    Ok(pair) => pair,
                    Err(reason) => {
                        result.reason = reason;
                        return result;
                    }
                };
                if base.get(&u64::MAX) != Some(&baseline_count)
                    || cand.get(&u64::MAX) != Some(&candidate_count)
                {
                    result.reason = "incomplete_population";
                    return result;
                }
                if !obs.is_sufficient(expected)
                    || baseline_count.min(candidate_count) < floor as u64
                {
                    return result;
                }
                result.baseline_bounds_ms = bucket_bounds(base, baseline_count, percentile);
                result.candidate_bounds_ms = bucket_bounds(cand, candidate_count, percentile);
                (result.kind, result.reason) =
                    match (result.baseline_bounds_ms, result.candidate_bounds_ms) {
                        (Some([lo, hi]), Some([low, high])) => {
                            if !exceeds(lo, high, limit) {
                                (
                                    Kind::Pass,
                                    if hi == 0 { "both_zero" } else { "within_limit" },
                                )
                            } else if exceeds(hi, low, limit) {
                                (
                                    Kind::Regression,
                                    if hi == 0 {
                                        "zero_baseline"
                                    } else {
                                        "above_limit"
                                    },
                                )
                            } else {
                                (Kind::Inconclusive, "ambiguous_bounds")
                            }
                        }
                        _ => (Kind::Inconclusive, "unbounded_tail"),
                    };
                result
            })
            .collect()
    }

    pub fn evaluate(
        self,
        obs: &crate::domain::Observation,
        expected: NonZeroU64,
    ) -> Vec<PercentileCheck> {
        self.evaluate_counts(obs, expected, expected)
    }

    /// Compare exact durations against independently planned revision counts.
    pub fn evaluate_counts(
        self,
        obs: &crate::domain::Observation,
        baseline_expected: NonZeroU64,
        candidate_expected: NonZeroU64,
    ) -> Vec<PercentileCheck> {
        let b = &obs.baseline_durations;
        let c = &obs.candidate_durations;
        let baseline_count = b.as_slice().len();
        let candidate_count = c.as_slice().len();
        let complete = |t: &RevisionTally, count: usize, expected: NonZeroU64| {
            t.observed == expected.get() && t.observed.checked_sub(t.http_5xx) == Some(count as u64)
        };
        self.limits()
            .map(|(percentile, floor, limit, required)| {
                let baseline_ns = nearest_rank(b, percentile);
                let candidate_ns = nearest_rank(c, percentile);
                let (kind, reason) = match (baseline_ns, candidate_ns) {
                    _ if obs.baseline.revision == obs.candidate.revision
                        || !complete(&obs.baseline, baseline_count, baseline_expected)
                        || !complete(&obs.candidate, candidate_count, candidate_expected) =>
                    {
                        (Kind::Inconclusive, "incomplete_population")
                    }
                    (Some(base), Some(cand)) if baseline_count.min(candidate_count) >= floor => {
                        if exceeds(base, cand, limit) {
                            (
                                Kind::Regression,
                                if base == 0 {
                                    "zero_baseline"
                                } else {
                                    "above_limit"
                                },
                            )
                        } else {
                            (
                                Kind::Pass,
                                if base == 0 {
                                    "both_zero"
                                } else {
                                    "within_limit"
                                },
                            )
                        }
                    }
                    _ => (Kind::Inconclusive, "insufficient_samples"),
                };
                PercentileCheck {
                    percentile,
                    required,
                    limit,
                    baseline_count: baseline_count as u64,
                    candidate_count: candidate_count as u64,
                    baseline_bounds_ms: None,
                    candidate_bounds_ms: None,
                    baseline_ns,
                    candidate_ns,
                    kind,
                    reason,
                }
            })
            .collect()
    }
}

impl Policy {
    pub fn assess(
        self,
        route: &RouteVerdict,
        floor: NonZeroU64,
        margin: MaxDeltaPp,
    ) -> Option<Assessment> {
        self.assess_with(route, floor, margin, Vec::new())
    }

    pub(crate) fn assess_with(
        self,
        route: &RouteVerdict,
        floor: NonZeroU64,
        margin: MaxDeltaPp,
        percentiles: Vec<PercentileCheck>,
    ) -> Option<Assessment> {
        if self.ceiling.is_none()
            && !self.strict
            && !self.incomplete_probes
            && percentiles.is_empty()
        {
            return None;
        }
        let check = |t: &RevisionTally, breach| {
            if let Some(limit) = self.ceiling {
                if !t.is_sufficient(floor) {
                    "insufficient"
                } else if limit.compare(t.http_5xx, t.observed).is_gt() {
                    breach
                } else {
                    "within_ceiling"
                }
            } else {
                "unchecked"
            }
        };
        let baseline = if self.both {
            check(&route.baseline, "unhealthy_baseline")
        } else {
            "unchecked"
        };
        let candidate = check(&route.candidate, "above_ceiling");
        let mut kind = route.kind();
        if baseline == "unhealthy_baseline" {
            kind = kind.max(Kind::Inconclusive);
        }
        if candidate == "above_ceiling" && route.verdict.kind() != Kind::Inconclusive {
            kind = Kind::Regression;
        }
        let confidence = self.strict.then(|| {
            let mut result = Confidence {
                delta_upper_pp: None,
                baseline_upper_pct: None,
                candidate_upper_pct: None,
                reason: "insufficient",
            };
            let delta = match route.verdict {
                Verdict::Inconclusive { .. } => return result,
                Verdict::Pass { delta_pp, .. } | Verdict::Regression { delta_pp, .. } => delta_pp,
            };
            let inv = 1.0 / route.baseline.observed as f64 + 1.0 / route.candidate.observed as f64;
            let upper = (delta + 100.0 * (20_f64.ln() * inv / 2.0).sqrt()).min(100.0);
            result.delta_upper_pp = Some(upper);
            let mut supported = upper <= margin.nearest_f64();
            if let Some(limit) = self.ceiling {
                let cand = upper_pct(&route.candidate);
                result.candidate_upper_pct = Some(cand);
                supported &= cand <= limit.value();
                if self.both {
                    let base = upper_pct(&route.baseline);
                    result.baseline_upper_pct = Some(base);
                    supported &= base <= limit.value();
                }
            }
            result.reason = if kind != Kind::Pass {
                "observed_breach"
            } else if supported {
                "supported"
            } else {
                kind = Kind::Inconclusive;
                "unresolved"
            };
            result
        });
        if self.incomplete_probes {
            kind = kind.max(Kind::Inconclusive);
        }
        let rate_kind = kind;
        kind = kind.max(worst(
            percentiles.iter().filter(|p| p.required).map(|p| p.kind),
        ));
        Some(Assessment {
            rate_kind,
            percentiles,
            incomplete_probes: self.incomplete_probes,
            confidence,
            kind,
            relative: route.verdict.kind(),
            ceiling_pct: self.ceiling.map(Percentage::value),
            baseline,
            candidate,
        })
    }
}

#[derive(Debug)]
pub struct DeadlineVerdict {
    pub kind: Kind,
    pub baseline_reason: &'static str,
    pub candidate_reason: &'static str,
}

pub fn judge_deadline(
    sample: &crate::domain::DeadlineSample,
    baseline: u64,
    candidate: u64,
    floor: u64,
) -> DeadlineVerdict {
    let check = |count: Result<u64, &'static str>, total| match count {
        Err(reason) => (Kind::Inconclusive, reason),
        Ok(_) if total < floor || total == 0 => (Kind::Inconclusive, "insufficient"),
        Ok(n) if n > total => (Kind::Inconclusive, "invalid_count"),
        Ok(n) if sample.minimum.compare(n, total).is_lt() => (Kind::Regression, "below_minimum"),
        Ok(_) => (Kind::Pass, "meets_minimum"),
    };
    let (b, baseline_reason) = check(sample.baseline, baseline);
    let (c, candidate_reason) = check(sample.candidate, candidate);
    let kind = if b == Kind::Inconclusive || c == Kind::Inconclusive {
        Kind::Inconclusive
    } else {
        c
    };
    DeadlineVerdict {
        kind,
        baseline_reason,
        candidate_reason,
    }
}

/// The verdict of one route and the counts and evidence that it rests on. `verdict` judges
/// the 5xx rate, and `latency` judges the p95 latency when a limit is given and the rate is
/// conclusive.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteVerdict {
    pub route: Route,
    pub verdict: Verdict,
    pub latency: Option<Latency>,
    pub baseline: RevisionTally,
    pub candidate: RevisionTally,
    pub evidence: Vec<Evidence>,
}

impl RouteVerdict {
    /// The worst kind of the checks of the route.
    pub fn kind(&self) -> Kind {
        worst(
            [self.verdict.kind()]
                .into_iter()
                .chain(self.latency.map(|l| l.kind())),
        )
    }

    /// The checks that regressed, in the order of `Check`.
    pub fn regressions(&self) -> Vec<Check> {
        let rate = (self.verdict.kind() == Kind::Regression).then_some(Check::Http5xxRate);
        let latency = self
            .latency
            .filter(|l| l.kind() == Kind::Regression)
            .map(|_| Check::P95Latency);
        rate.into_iter().chain(latency).collect()
    }
}

/// Judges each route on its own spans with the same expected count and limits, in the order
/// of the routes. The p95 latency is judged only with a limit, and only on a route whose 5xx
/// rate is conclusive.
pub fn judge_routes(
    observations: Vec<RouteObservation>,
    expected_per_revision: NonZeroU64,
    max_delta_pp: MaxDeltaPp,
    max_p95_increase_pct: Option<MaxP95IncreasePct>,
) -> Vec<RouteVerdict> {
    observations
        .into_iter()
        .map(|RouteObservation { route, observation }| {
            let mut verdict = judge(
                &observation.baseline,
                &observation.candidate,
                expected_per_revision,
                max_delta_pp,
            );
            let latency = match &mut verdict {
                Verdict::Inconclusive { .. } => None,
                Verdict::Pass { resolution, .. } | Verdict::Regression { resolution, .. } => {
                    max_p95_increase_pct.map(|limit| {
                        let (baseline, candidate) = (
                            &observation.baseline_durations,
                            &observation.candidate_durations,
                        );
                        let latency = judge_latency(baseline, candidate, limit);
                        let fewest = baseline.as_slice().len().min(candidate.as_slice().len());
                        if latency.kind() != Kind::Inconclusive && fewest < P95_SPANS {
                            resolution.warnings.push(Warning::FewSpansForP95);
                        }
                        latency
                    })
                }
            };
            RouteVerdict {
                verdict,
                latency,
                route,
                baseline: observation.baseline,
                candidate: observation.candidate,
                evidence: evidence(observation.candidate_failures),
            }
        })
        .collect()
}

/// The p95 by nearest rank: the duration at 1-based rank `ceil(95 n / 100)` of the `n`
/// durations in ascending order, which is always an observed duration. No durations have no
/// p95.
pub fn p95(durations: &Durations) -> Option<u64> {
    nearest_rank(durations, 95)
}

fn nearest_rank(durations: &Durations, percentile: u8) -> Option<u64> {
    let sorted = durations.as_slice();
    let rank = (sorted.len() as u128 * u128::from(percentile)).div_ceil(100);
    sorted
        .get(usize::try_from(rank).ok()?.checked_sub(1)?)
        .copied()
}

/// The candidate p95 `c` rose by more than the limit `m / 10^s` percent of the baseline p95
/// `b` when `c * 10^(s+2) > b * (10^(s+2) + m)`. The verdict compares integers, so an increase
/// equal to the limit passes, and a baseline p95 of 0 lets only a candidate p95 of 0 pass.
pub fn judge_latency(
    baseline: &Durations,
    candidate: &Durations,
    limit: MaxP95IncreasePct,
) -> Latency {
    let (Some(baseline_ns), Some(candidate_ns)) = (p95(baseline), p95(candidate)) else {
        return Latency::Inconclusive {
            baseline_p95_ns: p95(baseline),
            candidate_p95_ns: p95(candidate),
        };
    };
    let p95s = P95s {
        baseline_ns,
        candidate_ns,
    };
    if exceeds(baseline_ns, candidate_ns, limit) {
        Latency::Regression(p95s)
    } else {
        Latency::Pass(p95s)
    }
}

fn exceeds(baseline_ns: u64, candidate_ns: u64, limit: MaxP95IncreasePct) -> bool {
    let scale = 10u64.pow(limit.fraction_digits() + 2);
    let candidate_side = widening_mul(u128::from(candidate_ns), scale);
    let allowed_side = widening_mul(
        u128::from(scale) + u128::from(limit.mantissa()),
        baseline_ns,
    );
    candidate_side > allowed_side
}

/// `a * b` as `(high, low)` with `a * b = high * 2^64 + low`. Tuples of this form compare
/// in the order of the products.
fn widening_mul(a: u128, b: u64) -> (u128, u64) {
    let b = u128::from(b);
    let low = u128::from(a as u64) * b;
    let high = (a >> 64) * b + (low >> 64);
    (high, low as u64)
}

fn percent(numerator: u128, denominator: u128) -> f64 {
    numerator as f64 * 100.0 / denominator as f64
}

/// The candidate rate minus the baseline rate is `(rise - fall) / common_denominator`. The
/// verdict compares integers. Only `delta_pp` in the report is rounded to `f64`.
pub fn judge(
    baseline: &RevisionTally,
    candidate: &RevisionTally,
    expected_per_revision: NonZeroU64,
    max_delta_pp: MaxDeltaPp,
) -> Verdict {
    if baseline.populations(candidate).is_none()
        || !baseline.is_sufficient(expected_per_revision)
        || !candidate.is_sufficient(expected_per_revision)
    {
        return Verdict::Inconclusive {
            reason: InconclusiveReason::InsufficientSpans,
        };
    }
    let (b5, bn) = (u128::from(baseline.http_5xx), u128::from(baseline.observed));
    let (c5, cn) = (
        u128::from(candidate.http_5xx),
        u128::from(candidate.observed),
    );
    let (rise, fall, common_denominator) = (c5 * bn, b5 * cn, bn * cn);
    let increase = rise.checked_sub(fall);
    let delta_pp = match increase {
        Some(increase) => percent(increase, common_denominator),
        None => -percent(fall - rise, common_denominator),
    };
    let allowance_scale = 10u64.pow(max_delta_pp.fraction_digits() + 2);
    let within_allowance = increase.is_none_or(|increase| {
        widening_mul(increase, allowance_scale)
            <= widening_mul(common_denominator, max_delta_pp.mantissa())
    });
    let resolution = resolution(baseline, candidate, max_delta_pp);
    if within_allowance {
        Verdict::Pass {
            delta_pp,
            resolution,
        }
    } else {
        Verdict::Regression {
            delta_pp,
            resolution,
        }
    }
}

/// The 95% normal quantile 1.96 squared, as a fraction: `2401 / 625`.
const Z_SQUARED: (u64, u64) = (2401, 625);

/// What a run with these counts can tell apart at this allowance. With `b5` failures of `bn`
/// baseline spans and `c5` of `cn` candidate spans, the Agresti-Caffo interval adds one
/// failure and one success to each side: `xb = b5 + 1` of `nb = bn + 2`, and `xc = c5 + 1` of
/// `nc = cn + 2`. Its center is `xc/nc - xb/nb`, and its half width is `1.96` times the root of
/// `xc(nc - xc)/nc^3 + xb(nb - xb)/nb^3`.
fn resolution(
    baseline: &RevisionTally,
    candidate: &RevisionTally,
    max_delta_pp: MaxDeltaPp,
) -> Resolution {
    let scale = 10u128.pow(max_delta_pp.fraction_digits() + 2);
    let allowance = u128::from(max_delta_pp.mantissa());
    let mut warnings = Vec::new();
    if allowance * u128::from(candidate.observed) < scale {
        warnings.push(Warning::AllowanceBelowResolution);
    }
    let per_failure_pp = 100.0 / candidate.observed as f64;
    let (baseline, candidate) = (Plus2::of(baseline), Plus2::of(candidate));
    if allowance < scale && within_chance(baseline, candidate, allowance, scale) {
        warnings.push(Warning::AllowanceWithinChance);
    }
    Resolution {
        per_failure_pp,
        interval_pp: interval_pp(baseline, candidate),
        warnings,
    }
}

/// A tally with one more failure and one more success, the counts of the Agresti-Caffo
/// interval.
#[derive(Debug, Clone, Copy)]
struct Plus2 {
    failures: u128,
    successes: u128,
}

impl Plus2 {
    fn of(tally: &RevisionTally) -> Self {
        Self {
            failures: u128::from(tally.http_5xx) + 1,
            successes: u128::from(tally.observed.saturating_sub(tally.http_5xx)) + 1,
        }
    }

    fn spans(self) -> u128 {
        self.failures + self.successes
    }

    fn rate(self) -> f64 {
        self.failures as f64 / self.spans() as f64
    }
}

/// Whether the interval, cut to -1 and 1, holds a difference at most the allowance
/// `allowance / scale` and a difference above it. With `above` the center minus the allowance
/// over the common denominator, that is `above^2 <= 1.96^2 * spread`, where equality counts
/// only at the lower end, because the allowance itself passes.
fn within_chance(baseline: Plus2, candidate: Plus2, allowance: u128, scale: u128) -> bool {
    let (xb, nb) = (Wide::of(baseline.failures), Wide::of(baseline.spans()));
    let (xc, nc) = (Wide::of(candidate.failures), Wide::of(candidate.spans()));
    let scale = Wide::of(scale);
    let rise = xc.times(nb).times(scale);
    let fall = xb
        .times(nc)
        .times(scale)
        .plus(Wide::of(allowance).times(nc).times(nb));
    let (side, above) = match rise.cmp(&fall) {
        Ordering::Less => (Ordering::Less, fall.minus(rise)),
        side => (side, rise.minus(fall)),
    };
    let cube = |n: Wide| n.times(n).times(n);
    let spread = xc
        .times(Wide::of(candidate.successes))
        .times(cube(nb))
        .plus(xb.times(Wide::of(baseline.successes)).times(cube(nc)));
    let squared = Wide::of(u128::from(Z_SQUARED.1))
        .times(above)
        .times(above)
        .times(nc)
        .times(nb);
    let reach = Wide::of(u128::from(Z_SQUARED.0))
        .times(spread)
        .times(scale)
        .times(scale);
    match squared.cmp(&reach) {
        Ordering::Less => true,
        Ordering::Equal => side == Ordering::Greater,
        Ordering::Greater => false,
    }
}

/// The interval in percentage points, for reading. The warning does not use it.
fn interval_pp(baseline: Plus2, candidate: Plus2) -> (f64, f64) {
    let variance = |side: Plus2| side.rate() * (1.0 - side.rate()) / side.spans() as f64;
    let center = candidate.rate() - baseline.rate();
    let half = 1.96 * (variance(candidate) + variance(baseline)).sqrt();
    (
        (center - half).max(-1.0) * 100.0,
        (center + half).min(1.0) * 100.0,
    )
}

const LIMBS: usize = 9;

/// An unsigned integer of `64 * LIMBS` bits, least significant limb first. The sides of the
/// comparison in `within_chance` need at most 530 bits for `u64` counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Wide([u64; LIMBS]);

impl Wide {
    fn of(value: u128) -> Self {
        let mut limbs = [0; LIMBS];
        for (limb, part) in limbs.iter_mut().zip([value as u64, (value >> 64) as u64]) {
            *limb = part;
        }
        Self(limbs)
    }

    fn times(self, other: Self) -> Self {
        let mut product = [0u64; LIMBS];
        for (shift, &a) in self.0.iter().enumerate() {
            let mut carry = 0u128;
            for (slot, &b) in product.iter_mut().skip(shift).zip(other.0.iter()) {
                let sum = u128::from(*slot) + u128::from(a) * u128::from(b) + carry;
                *slot = sum as u64;
                carry = sum >> 64;
            }
        }
        Self(product)
    }

    fn plus(self, other: Self) -> Self {
        let mut sum = [0u64; LIMBS];
        let mut carry = 0u128;
        for ((slot, &a), &b) in sum.iter_mut().zip(self.0.iter()).zip(other.0.iter()) {
            let total = u128::from(a) + u128::from(b) + carry;
            *slot = total as u64;
            carry = total >> 64;
        }
        Self(sum)
    }

    /// `self - other` for `self >= other`.
    fn minus(self, other: Self) -> Self {
        let mut difference = [0u64; LIMBS];
        let mut borrow = false;
        for ((slot, &a), &b) in difference.iter_mut().zip(self.0.iter()).zip(other.0.iter()) {
            let (step, under) = a.overflowing_sub(b);
            let (value, under_again) = step.overflowing_sub(u64::from(borrow));
            *slot = value;
            borrow = under || under_again;
        }
        Self(difference)
    }
}

impl Ord for Wide {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.iter().rev().cmp(other.0.iter().rev())
    }
}

impl PartialOrd for Wide {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The first failed candidate spans by trace ID, whatever the verdict is.
pub fn evidence(mut candidate_failures: Vec<ServerSpan>) -> Vec<Evidence> {
    candidate_failures.sort_by(|a, b| (&a.trace_id, &a.span_id).cmp(&(&b.trace_id, &b.span_id)));
    candidate_failures
        .into_iter()
        .take(MAX_EVIDENCE)
        .map(|span| Evidence {
            trace_id: span.trace_id,
            http_status: span.http_status,
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn tally(revision: &str, observed: u64, http_5xx: u64) -> RevisionTally {
        RevisionTally {
            revision: revision.parse().unwrap(),
            observed,
            http_5xx,
        }
    }

    #[test]
    fn mutation_exact_tail_stops_at_adjacent_probabilities() {
        for threshold in [0.5_f64, 0.5_f64.next_up()] {
            let mut evaluated = std::collections::BTreeSet::new();
            let upper = invert_lower_tail(|p: f64| {
                assert!(evaluated.insert(p.to_bits()));
                if p < threshold {
                    0.1
                } else if p == threshold {
                    0.05
                } else {
                    0.01
                }
            });
            assert_eq!(upper, threshold);
        }
    }

    #[test]
    fn mutation_confidence_boundaries() {
        assert_eq!("100".parse::<Percentage>().unwrap().value(), 100.0);
        assert!("101".parse::<Percentage>().is_err());
        assert_eq!("99.99".parse::<Percentage>().unwrap().value(), 99.99);
        for (k, expected) in [
            (2, 0.6282284546723427),
            (64, 7.82153559715572),
            (65, 10.370227560204949),
            (999, 100.0),
        ] {
            let actual = upper_pct(&tally("a", 1000, k));
            assert!((actual - expected).abs() < 1e-10, "{k}: {actual}");
        }
    }

    #[test]
    fn mutation_strict_both_requires_independent_baseline_support() {
        let floor = NonZeroU64::new(1000).unwrap();
        let margin = "10".parse().unwrap();
        let baseline = tally("base", 2000, 0);
        let candidate = tally("cand", 3000, 0);
        let route = RouteVerdict {
            route: "GET /".parse().unwrap(),
            verdict: judge(&baseline, &candidate, floor, margin),
            baseline,
            candidate,
            latency: None,
            evidence: vec![],
        };
        for (both, limit, want) in [
            (false, "0.1", Kind::Pass),
            (true, "0.1", Kind::Inconclusive),
            (true, "0.15", Kind::Pass),
            (true, "0.09", Kind::Inconclusive),
        ] {
            let policy = Policy {
                strict: true,
                both,
                ceiling: Some(limit.parse().unwrap()),
                incomplete_probes: false,
            };
            let assessment = policy.assess(&route, floor, margin).unwrap();
            assert_eq!(assessment.kind, want, "{both} {limit}");
            assert_eq!(
                assessment.confidence.unwrap().baseline_upper_pct.is_some(),
                both
            );
        }
    }

    #[test]
    fn mutation_deadline_rejects_impossible_counts() {
        for (base, cand) in [(1001, 1000), (1000, 1001)] {
            let sample = crate::domain::DeadlineSample {
                milliseconds: NonZeroU64::new(2000).unwrap(),
                minimum: "99".parse().unwrap(),
                baseline: Ok(base),
                candidate: Ok(cand),
            };
            let outcome = judge_deadline(&sample, 1000, 1000, 1000);
            assert_eq!(outcome.kind, Kind::Inconclusive);
            assert_eq!(
                if base > 1000 {
                    outcome.baseline_reason
                } else {
                    outcome.candidate_reason
                },
                "invalid_count"
            );
        }
    }

    #[test]
    fn deadline_requires_complete_populations() {
        let mut sample = crate::domain::DeadlineSample {
            milliseconds: NonZeroU64::new(2000).unwrap(),
            minimum: "99".parse().unwrap(),
            baseline: Ok(990),
            candidate: Ok(990),
        };
        assert_eq!(judge_deadline(&sample, 1000, 1000, 1000).kind, Kind::Pass);
        sample.candidate = Ok(989);
        assert_eq!(
            judge_deadline(&sample, 1000, 1000, 1000).kind,
            Kind::Regression
        );
        assert_eq!(
            judge_deadline(&sample, 1000, 999, 1000).kind,
            Kind::Inconclusive
        );
        sample.baseline = Ok(0);
        assert_eq!(judge_deadline(&sample, 0, 1000, 1).kind, Kind::Inconclusive);
    }

    #[test]
    fn fixed_look_upper_bounds() {
        for (n, k, want) in [
            (2000, 0, 0.149674),
            (3000, 0, 0.099808),
            (3000, 1, 0.15803018274587746),
            (10000, 1, 0.04742976591654569),
        ] {
            assert!((upper_pct(&tally("a", n, k)) - want).abs() < 0.000001);
        }
        for (n, k, pass) in [
            (2994, 0, false),
            (2995, 0, true),
            (3000, 1, false),
            (3000, 4, false),
            (u64::MAX, 1, true),
            (u64::MAX, u64::MAX, false),
        ] {
            assert_eq!(upper_pct(&tally("a", n, k)) <= 0.1, pass);
        }
    }

    #[test]
    fn inclusive_ceiling_and_delta() {
        for bad in ["-1", "101", "NaN", "inf", "1.", "100.000000001"] {
            assert!(bad.parse::<Percentage>().is_err());
        }
        for (limit, f) in [("0", 0), ("100", u64::MAX)] {
            assert!(
                limit
                    .parse::<Percentage>()
                    .unwrap()
                    .compare(f, u64::MAX)
                    .is_eq()
            );
        }
        let floor = NonZeroU64::new(10000).unwrap();
        for (b, c, n, want) in [
            (5, 10, 10000, Kind::Pass),
            (5, 11, 10000, Kind::Regression),
            (9, 11, 10000, Kind::Regression),
            (0, 6, 10000, Kind::Regression),
            (200, 200, 10000, Kind::Regression),
            (200, 1, 10000, Kind::Inconclusive),
            (0, 0, 9999, Kind::Inconclusive),
        ] {
            let baseline = tally("base", 10000, b);
            let candidate = tally("cand", n, c);
            let verdict = judge(&baseline, &candidate, floor, "0.05".parse().unwrap());
            let route = RouteVerdict {
                route: "GET /a".parse().unwrap(),
                baseline,
                candidate,
                verdict,
                latency: None,
                evidence: vec![],
            };
            let policy = Policy {
                ceiling: Some("0.1".parse().unwrap()),
                both: true,
                strict: false,
                incomplete_probes: false,
            };
            assert_eq!(
                policy
                    .assess(&route, floor, "0.05".parse().unwrap())
                    .unwrap()
                    .kind,
                want
            );
            if b == 200 && c == 1 {
                assert_eq!(
                    Policy {
                        both: false,
                        ..policy
                    }
                    .assess(&route, floor, "0.05".parse().unwrap())
                    .unwrap()
                    .kind,
                    Kind::Pass
                );
            }
        }
    }

    fn failure(trace: char, status: u16) -> ServerSpan {
        ServerSpan {
            trace_id: trace.to_string().repeat(32).parse().unwrap(),
            span_id: "0".repeat(16).parse().unwrap(),
            revision: "cand".parse().unwrap(),
            http_status: HttpStatus::try_from(status).unwrap(),
            duration_ns: None,
        }
    }

    fn run(baseline: RevisionTally, candidate: RevisionTally) -> Verdict {
        judge(
            &baseline,
            &candidate,
            NonZeroU64::new(100).unwrap(),
            "5".parse().unwrap(),
        )
    }

    fn outcome(verdict: &Verdict) -> (&'static str, f64) {
        match verdict {
            Verdict::Pass { delta_pp, .. } => ("pass", *delta_pp),
            Verdict::Regression { delta_pp, .. } => ("regression", *delta_pp),
            Verdict::Inconclusive { .. } => panic!("{verdict:?}"),
        }
    }

    fn resolution_of((bn, b5): (u64, u64), (cn, c5): (u64, u64), allowance: &str) -> Resolution {
        match judge(
            &tally("base", bn, b5),
            &tally("cand", cn, c5),
            NonZeroU64::new(1).unwrap(),
            allowance.parse().unwrap(),
        ) {
            Verdict::Pass { resolution, .. } | Verdict::Regression { resolution, .. } => resolution,
            verdict @ Verdict::Inconclusive { .. } => panic!("{verdict:?}"),
        }
    }

    fn warnings(baseline: (u64, u64), candidate: (u64, u64), allowance: &str) -> Vec<Warning> {
        resolution_of(baseline, candidate, allowance).warnings
    }

    const BOTH: [Warning; 2] = [
        Warning::AllowanceBelowResolution,
        Warning::AllowanceWithinChance,
    ];

    #[test]
    fn a_hundred_requests_cannot_resolve_half_a_point() {
        let resolution = resolution_of((100, 0), (100, 0), "0.5");
        assert_eq!(resolution.per_failure_pp, 1.0);
        assert_eq!(resolution.warnings, BOTH);
        let (low, high) = resolution.interval_pp;
        assert!((high - 2.704154483456848).abs() < 1e-12, "{high}");
        assert_eq!(low, -high);
    }

    #[test]
    fn ten_thousand_requests_resolve_half_a_point() {
        let resolution = resolution_of((10_000, 0), (10_000, 0), "0.5");
        assert_eq!(resolution.per_failure_pp, 0.01);
        assert_eq!(resolution.warnings, []);
        let (low, high) = resolution.interval_pp;
        assert!((high - 0.027711657804155028).abs() < 1e-12, "{high}");
        assert_eq!(low, -high);
    }

    #[test]
    fn the_warnings_do_not_change_the_verdict() {
        let verdict = judge(
            &tally("base", 100, 0),
            &tally("cand", 100, 1),
            NonZeroU64::new(100).unwrap(),
            "0.5".parse().unwrap(),
        );
        assert_eq!(outcome(&verdict), ("regression", 1.0));
        let Verdict::Regression { resolution, .. } = verdict else {
            panic!("{verdict:?}");
        };
        assert_eq!(resolution.warnings, BOTH);
    }

    #[test]
    fn an_allowance_equal_to_the_resolution_does_not_warn_and_one_just_below_does() {
        let below = Warning::AllowanceBelowResolution;
        assert!(!warnings((100, 0), (100, 0), "1").contains(&below));
        assert!(warnings((100, 0), (100, 0), "0.999999999").contains(&below));
        assert!(!warnings((1, 0), (3, 0), "33.333333334").contains(&below));
        assert!(warnings((1, 0), (3, 0), "33.333333333").contains(&below));
    }

    #[test]
    fn the_resolution_is_the_step_of_the_candidate_not_of_the_baseline() {
        let resolution = resolution_of((10, 0), (400, 0), "0.5");
        assert_eq!(resolution.per_failure_pp, 0.25);
        assert!(
            !resolution
                .warnings
                .contains(&Warning::AllowanceBelowResolution)
        );
    }

    #[test]
    fn an_allowance_at_the_upper_end_of_the_interval_passes_every_difference_in_it() {
        let chance = Warning::AllowanceWithinChance;
        assert!(!warnings((6, 3), (6, 3), "49").contains(&chance));
        assert!(warnings((6, 3), (6, 3), "48.999999999").contains(&chance));
    }

    #[test]
    fn an_allowance_at_the_lower_end_of_the_interval_passes_one_difference_in_it() {
        let chance = Warning::AllowanceWithinChance;
        assert!(warnings((18, 3), (3, 3), "20.8").contains(&chance));
        assert!(!warnings((18, 3), (3, 3), "20.799999999").contains(&chance));
    }

    #[test]
    fn the_boundaries_in_the_design_give_these_warnings() {
        let (below, chance) = (
            Warning::AllowanceBelowResolution,
            Warning::AllowanceWithinChance,
        );
        let rows = [
            ((100, 0), (100, 0), "0.5", BOTH.to_vec()),
            ((10_000, 0), (10_000, 0), "0.5", vec![]),
            ((100, 0), (100, 0), "1", vec![chance]),
            ((100, 0), (100, 0), "0.999999999", BOTH.to_vec()),
            ((6, 3), (6, 3), "49", vec![]),
            ((6, 3), (6, 3), "48.999999999", vec![chance]),
            ((18, 3), (3, 3), "20.8", BOTH.to_vec()),
            ((18, 3), (3, 3), "20.799999999", vec![below]),
            ((1, 0), (1, 1), "100", vec![]),
            ((1, 0), (1, 1), "99.999999999", BOTH.to_vec()),
        ];
        for (baseline, candidate, allowance, want) in rows {
            assert_eq!(
                warnings(baseline, candidate, allowance),
                want,
                "{baseline:?} {candidate:?} {allowance}"
            );
        }
    }

    #[test]
    fn an_allowance_of_a_hundred_points_passes_every_difference_so_chance_cannot_flip_it() {
        let chance = Warning::AllowanceWithinChance;
        assert!(!warnings((1, 0), (1, 1), "100").contains(&chance));
        assert!(warnings((1, 0), (1, 1), "99.999999999").contains(&chance));
    }

    #[test]
    fn the_interval_is_cut_to_a_hundred_points_on_either_side() {
        assert_eq!(resolution_of((1, 0), (1, 1), "5").interval_pp.1, 100.0);
        assert_eq!(resolution_of((1, 1), (1, 0), "5").interval_pp.0, -100.0);
    }

    fn requests_to_resolve(per_mille: u64, allowance: &str) -> u64 {
        let quiet = |n: u64| {
            let side = (n, n * per_mille / 1000);
            warnings(side, side, allowance).is_empty()
        };
        let mut high = 1;
        while !quiet(high) {
            high *= 2;
        }
        let mut low = high / 2;
        while low + 1 < high {
            let middle = low + (high - low) / 2;
            if quiet(middle) {
                high = middle;
            } else {
                low = middle;
            }
        }
        let window = 3000 / per_mille.max(1);
        let horizon = high + window;
        assert!((horizon..horizon + window).all(quiet));
        (low.max(1)..=horizon)
            .rev()
            .find(|&n| !quiet(n))
            .map_or(1, |n| n + 1)
    }

    fn grouped(n: u64) -> String {
        let digits = n.to_string();
        let mut out = String::new();
        for (i, digit) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i).is_multiple_of(3) {
                out.push(',');
            }
            out.push(digit);
        }
        out
    }

    fn usage_table() -> String {
        let allowances = ["0.1", "0.5", "1", "2", "5"];
        let mut lines = vec![
            format!(
                "| Baseline 5xx rate | {} |",
                allowances.map(|a| format!("{a} pp")).join(" | ")
            ),
            format!("| ---{} |", " | ---:".repeat(allowances.len())),
        ];
        for (per_mille, rate) in [(0, "0%"), (1, "0.1%"), (10, "1%"), (50, "5%")] {
            let cells = allowances.map(|a| grouped(requests_to_resolve(per_mille, a)));
            lines.push(format!("| {rate} | {} |", cells.join(" | ")));
        }
        lines.join("\n")
    }

    #[test]
    fn the_usage_table_of_request_counts_is_the_count_that_resolves_each_allowance() {
        let table = usage_table();
        assert!(
            include_str!("../docs/usage.md").contains(&table),
            "docs/usage.md needs this table:\n{table}"
        );
    }

    #[test]
    fn wide_numbers_carry_into_every_limb() {
        let all_ones = Wide::of(u128::MAX);
        let two_to_the_64 = Wide::of(1 << 64);
        let two_to_the_256 = two_to_the_64
            .times(two_to_the_64)
            .times(two_to_the_64)
            .times(two_to_the_64);
        let one = Wide::of(1);
        assert_eq!(
            all_ones
                .times(all_ones)
                .plus(all_ones)
                .plus(all_ones)
                .plus(one),
            two_to_the_256
        );
        let two_to_the_512 = two_to_the_256.times(two_to_the_256);
        assert_eq!(two_to_the_512.0, [0, 0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(
            two_to_the_512.minus(one).0,
            [
                u64::MAX,
                u64::MAX,
                u64::MAX,
                u64::MAX,
                u64::MAX,
                u64::MAX,
                u64::MAX,
                u64::MAX,
                0
            ]
        );
        assert!(two_to_the_512 > two_to_the_512.minus(one));
    }

    #[test]
    fn the_largest_counts_are_resolved_without_overflow() {
        let max = u64::MAX;
        assert_eq!(warnings((max, 0), (max, max), "99.999999999"), []);
        assert_eq!(warnings((max, 0), (max, 0), "0.000000001"), []);
        assert_eq!(warnings((max, max), (max, max), "0"), BOTH);
        assert_eq!(warnings((max, 0), (max, 1), "0"), BOTH);
    }

    #[test]
    fn increase_equal_to_the_allowance_passes() {
        let verdict = run(tally("base", 100, 0), tally("cand", 100, 5));
        assert_eq!(outcome(&verdict), ("pass", 5.0));
    }

    #[test]
    fn increase_equal_to_the_allowance_passes_when_the_rates_are_not_exact_in_binary() {
        let verdict = judge(
            &tally("base", 30, 7),
            &tally("cand", 30, 10),
            NonZeroU64::new(30).unwrap(),
            "10".parse().unwrap(),
        );
        assert_eq!(outcome(&verdict), ("pass", 10.0));
    }

    #[test]
    fn increase_just_over_the_allowance_is_a_regression() {
        let verdict = run(tally("base", 100, 0), tally("cand", 100, 6));
        assert_eq!(outcome(&verdict), ("regression", 6.0));
    }

    #[test]
    fn an_increase_equal_to_an_allowance_that_is_not_exact_in_binary_passes() {
        let verdict = judge(
            &tally("base", 1000, 0),
            &tally("cand", 1000, 3),
            NonZeroU64::new(1000).unwrap(),
            "0.3".parse().unwrap(),
        );
        assert_eq!(outcome(&verdict), ("pass", 0.3));
    }

    #[test]
    fn an_allowance_is_exact_to_its_ninth_fraction_digit() {
        let baseline = tally("base", 1_000_000_000, 0);
        let candidate = tally("cand", 1_000_000_000, 1);
        let expected = NonZeroU64::new(1).unwrap();
        let at = judge(
            &baseline,
            &candidate,
            expected,
            "0.000000100".parse().unwrap(),
        );
        let below = judge(
            &baseline,
            &candidate,
            expected,
            "0.000000099".parse().unwrap(),
        );
        assert_eq!(outcome(&at), ("pass", 1e-7));
        assert_eq!(outcome(&below), ("regression", 1e-7));
    }

    #[test]
    fn an_increase_slightly_above_the_allowance_with_tens_of_millions_of_spans_is_a_regression() {
        let verdict = judge(
            &tally("base", 29_273_374, 41_739),
            &tally("cand", 29_070_819, 28_821_561),
            NonZeroU64::new(100).unwrap(),
            "99".parse().unwrap(),
        );
        assert!(matches!(verdict, Verdict::Regression { .. }), "{verdict:?}");
    }

    #[test]
    fn the_largest_counts_are_judged_without_overflow() {
        let baseline = tally("base", u64::MAX, 0);
        let candidate = tally("cand", u64::MAX, u64::MAX);
        let expected = NonZeroU64::new(u64::MAX).unwrap();
        let at = judge(&baseline, &candidate, expected, "100".parse().unwrap());
        let below = judge(
            &baseline,
            &candidate,
            expected,
            "99.999999999".parse().unwrap(),
        );
        assert_eq!(outcome(&at), ("pass", 100.0));
        assert_eq!(outcome(&below), ("regression", 100.0));
    }

    #[test]
    fn a_decrease_is_a_negative_delta_and_passes() {
        let verdict = run(tally("base", 100, 8), tally("cand", 100, 4));
        assert_eq!(outcome(&verdict), ("pass", -4.0));
    }

    #[test]
    fn baseline_failures_are_subtracted() {
        let verdict = run(tally("base", 100, 8), tally("cand", 100, 12));
        assert_eq!(outcome(&verdict), ("pass", 4.0));
    }

    #[test]
    fn rates_use_observed_counts_not_the_expected_count() {
        let verdict = run(tally("base", 200, 0), tally("cand", 100, 5));
        assert_eq!(outcome(&verdict), ("pass", 5.0));
    }

    #[test]
    fn a_short_candidate_is_inconclusive_even_with_failures() {
        let verdict = run(tally("base", 100, 0), tally("cand", 99, 50));
        assert_eq!(
            verdict,
            Verdict::Inconclusive {
                reason: InconclusiveReason::InsufficientSpans
            }
        );
    }

    #[test]
    fn a_short_baseline_is_inconclusive() {
        let verdict = run(tally("base", 80, 0), tally("cand", 100, 0));
        assert_eq!(
            verdict,
            Verdict::Inconclusive {
                reason: InconclusiveReason::InsufficientSpans
            }
        );
    }

    #[test]
    fn the_kinds_run_from_pass_through_inconclusive_to_regression() {
        assert!(Kind::Pass < Kind::Inconclusive);
        assert!(Kind::Inconclusive < Kind::Regression);
    }

    #[test]
    fn one_regression_makes_a_run_of_routes_a_regression_whatever_the_others_are() {
        let pass = run(tally("base", 100, 0), tally("cand", 100, 0));
        let regression = run(tally("base", 100, 0), tally("cand", 100, 10));
        let short = run(tally("base", 100, 0), tally("cand", 80, 0));
        let [pass, regression, short] = [pass, regression, short].map(|v| v.kind());
        assert_eq!(worst([pass, regression, short]), Kind::Regression);
        assert_eq!(worst([short, regression]), Kind::Regression);
        assert_eq!(worst([regression, pass]), Kind::Regression);
        assert_eq!(worst([pass, short, pass]), Kind::Inconclusive);
        assert_eq!(worst([short, pass]), Kind::Inconclusive);
        assert_eq!(worst([pass, pass]), Kind::Pass);
        assert_eq!(worst([]), Kind::Pass);
    }

    #[test]
    fn each_route_is_judged_on_its_own_spans_and_keeps_its_evidence() {
        let observation =
            |route: &str, candidate: RevisionTally, failures: Vec<ServerSpan>| RouteObservation {
                route: route.parse().unwrap(),
                observation: crate::domain::Observation {
                    baseline: tally("base", 100, 0),
                    candidate,
                    candidate_failures: failures,
                    baseline_durations: crate::domain::Durations::default(),
                    candidate_durations: crate::domain::Durations::default(),
                },
            };
        let judged = judge_routes(
            vec![
                observation("GET /a", tally("cand", 100, 0), Vec::new()),
                observation(
                    "GET /b",
                    tally("cand", 100, 10),
                    vec![failure('c', 503), failure('b', 500)],
                ),
            ],
            NonZeroU64::new(100).unwrap(),
            "5".parse().unwrap(),
            None,
        );
        let got: Vec<(&str, Kind, Vec<char>)> = judged
            .iter()
            .map(|j| {
                (
                    j.route.as_str(),
                    j.verdict.kind(),
                    j.evidence
                        .iter()
                        .map(|e| e.trace_id.as_str().chars().next().unwrap())
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("GET /a", Kind::Pass, vec![]),
                ("GET /b", Kind::Regression, vec!['b', 'c'])
            ]
        );
        let cart = judged.last().unwrap();
        assert_eq!(cart.candidate, tally("cand", 100, 10));
        assert_eq!(cart.baseline, tally("base", 100, 0));
    }

    #[test]
    fn evidence_is_the_first_three_candidate_failures_by_trace_id() {
        let failures = vec![
            failure('d', 500),
            failure('b', 503),
            failure('a', 502),
            failure('c', 500),
        ];
        let evidence = evidence(failures);
        let got: Vec<(String, u16)> = evidence
            .iter()
            .map(|e| (e.trace_id.as_str().to_owned(), e.http_status.code()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("a".repeat(32), 502),
                ("b".repeat(32), 503),
                ("c".repeat(32), 500)
            ]
        );
    }

    fn durations(values: &[u64]) -> Durations {
        Durations::from(values.to_vec())
    }

    fn latency(baseline: &[u64], candidate: &[u64], limit: &str) -> Latency {
        judge_latency(
            &durations(baseline),
            &durations(candidate),
            limit.parse().unwrap(),
        )
    }

    fn p95s(baseline_ns: u64, candidate_ns: u64) -> P95s {
        P95s {
            baseline_ns,
            candidate_ns,
        }
    }

    #[test]
    fn the_p95_is_the_duration_at_the_nearest_rank_of_95_percent() {
        let first = |n: u64| p95(&durations(&(1..=n).collect::<Vec<_>>()));
        assert_eq!(first(0), None);
        assert_eq!(first(1), Some(1));
        assert_eq!(first(19), Some(19));
        assert_eq!(first(20), Some(19));
        assert_eq!(first(21), Some(20));
        assert_eq!(first(100), Some(95));
        assert_eq!(first(101), Some(96));
        assert_eq!(p95(&durations(&[9, 1, 5])), Some(9));
    }

    #[test]
    fn an_increase_of_the_p95_equal_to_the_limit_passes_and_one_nanosecond_more_does_not() {
        let base = [100; 20];
        assert_eq!(
            latency(&base, &[150; 20], "50"),
            Latency::Pass(p95s(100, 150))
        );
        assert_eq!(
            latency(&base, &[151; 20], "50"),
            Latency::Regression(p95s(100, 151))
        );
        assert_eq!(
            latency(&[1000], &[1125], "12.5"),
            Latency::Pass(p95s(1000, 1125))
        );
        assert_eq!(
            latency(&[1000], &[1126], "12.5"),
            Latency::Regression(p95s(1000, 1126))
        );
    }

    #[test]
    fn a_limit_of_0_passes_only_a_p95_that_did_not_rise() {
        assert_eq!(latency(&[7], &[7], "0"), Latency::Pass(p95s(7, 7)));
        assert_eq!(latency(&[7], &[6], "0"), Latency::Pass(p95s(7, 6)));
        assert_eq!(latency(&[7], &[8], "0"), Latency::Regression(p95s(7, 8)));
    }

    #[test]
    fn a_baseline_p95_of_0_lets_only_a_candidate_p95_of_0_pass() {
        assert_eq!(latency(&[0], &[0], "1000"), Latency::Pass(p95s(0, 0)));
        assert_eq!(latency(&[0], &[1], "1000"), Latency::Regression(p95s(0, 1)));
    }

    #[test]
    fn the_largest_durations_and_limits_are_judged_without_overflow() {
        let top = u64::MAX;
        assert_eq!(latency(&[top], &[top], "0"), Latency::Pass(p95s(top, top)));
        assert_eq!(
            latency(&[1], &[top], "18446744073709551615"),
            Latency::Regression(p95s(1, top))
        );
        let half = 1 << 63;
        assert_eq!(
            latency(&[half], &[top], "100"),
            Latency::Pass(p95s(half, top))
        );
        assert_eq!(
            latency(&[half], &[top], "99.999999999"),
            Latency::Regression(p95s(half, top))
        );
        assert_eq!(
            latency(&[half], &[top], "18446744073709551615"),
            Latency::Pass(p95s(half, top))
        );
        assert_eq!(
            latency(&[top - 1], &[top], "0.000000001"),
            Latency::Pass(p95s(top - 1, top))
        );
    }

    #[test]
    fn a_revision_without_a_span_without_a_5xx_has_no_p95_and_leaves_latency_inconclusive() {
        assert_eq!(
            latency(&[], &[5], "20"),
            Latency::Inconclusive {
                baseline_p95_ns: None,
                candidate_p95_ns: Some(5)
            }
        );
        assert_eq!(
            latency(&[5], &[], "20"),
            Latency::Inconclusive {
                baseline_p95_ns: Some(5),
                candidate_p95_ns: None
            }
        );
    }

    fn observed(
        route: &str,
        (bn, b5): (u64, u64),
        (cn, c5): (u64, u64),
        baseline_durations: &[u64],
        candidate_durations: &[u64],
    ) -> RouteObservation {
        RouteObservation {
            route: route.parse().unwrap(),
            observation: crate::domain::Observation {
                baseline: tally("base", bn, b5),
                candidate: tally("cand", cn, c5),
                candidate_failures: Vec::new(),
                baseline_durations: durations(baseline_durations),
                candidate_durations: durations(candidate_durations),
            },
        }
    }

    fn judged(observation: RouteObservation, limit: Option<&str>) -> RouteVerdict {
        judge_routes(
            vec![observation],
            NonZeroU64::new(100).unwrap(),
            "5".parse().unwrap(),
            limit.map(|limit| limit.parse().unwrap()),
        )
        .remove(0)
    }

    #[test]
    fn without_a_limit_latency_is_not_judged_and_the_verdict_is_the_verdict_of_the_rate() {
        let slow = observed("GET /", (100, 0), (100, 0), &[1; 100], &[9; 100]);
        let verdict = judged(slow, None);
        assert_eq!(verdict.latency, None);
        assert_eq!(verdict.kind(), Kind::Pass);
        assert_eq!(
            verdict.verdict,
            run(tally("base", 100, 0), tally("cand", 100, 0))
        );
    }

    #[test]
    fn a_slow_candidate_without_more_failures_is_a_regression_of_latency_alone() {
        let slow = observed("GET /", (100, 0), (100, 0), &[10; 100], &[30; 100]);
        let verdict = judged(slow, Some("20"));
        assert_eq!(verdict.verdict.kind(), Kind::Pass);
        assert_eq!(verdict.latency, Some(Latency::Regression(p95s(10, 30))));
        assert_eq!(verdict.kind(), Kind::Regression);
        assert_eq!(verdict.regressions(), [Check::P95Latency]);
    }

    #[test]
    fn a_route_whose_rate_and_latency_both_rose_names_both_checks() {
        let both = observed("GET /", (100, 0), (100, 10), &[10; 100], &[30; 90]);
        let verdict = judged(both, Some("20"));
        assert_eq!(verdict.kind(), Kind::Regression);
        assert_eq!(
            verdict.regressions(),
            [Check::Http5xxRate, Check::P95Latency]
        );
        let rate_only = judged(
            observed("GET /", (100, 0), (100, 10), &[10; 100], &[10; 90]),
            Some("20"),
        );
        assert_eq!(rate_only.regressions(), [Check::Http5xxRate]);
        assert_eq!(
            judged(
                observed("GET /", (100, 0), (100, 0), &[10; 100], &[10; 100]),
                Some("20")
            )
            .regressions(),
            []
        );
    }

    #[test]
    fn a_route_with_too_few_spans_for_the_rate_is_inconclusive_and_its_latency_is_not_judged() {
        let short = observed("GET /", (100, 0), (80, 0), &[10; 100], &[90; 80]);
        let verdict = judged(short, Some("20"));
        assert_eq!(verdict.latency, None);
        assert_eq!(verdict.kind(), Kind::Inconclusive);
        assert_eq!(verdict.regressions(), []);
    }

    #[test]
    fn a_route_whose_latency_is_inconclusive_is_inconclusive_unless_its_rate_regressed() {
        let all_failed = observed("GET /", (100, 100), (100, 100), &[], &[]);
        let verdict = judged(all_failed, Some("20"));
        assert_eq!(verdict.verdict.kind(), Kind::Pass);
        assert_eq!(verdict.kind(), Kind::Inconclusive);
        let worse = observed("GET /", (100, 0), (100, 100), &[10; 100], &[]);
        assert_eq!(judged(worse, Some("20")).kind(), Kind::Regression);
    }

    fn rate_warnings(verdict: &RouteVerdict) -> Vec<Warning> {
        match &verdict.verdict {
            Verdict::Pass { resolution, .. } | Verdict::Regression { resolution, .. } => {
                resolution.warnings.clone()
            }
            Verdict::Inconclusive { .. } => panic!("{verdict:?}"),
        }
    }

    #[test]
    fn fewer_than_72_spans_without_a_5xx_on_either_side_warn_and_leave_the_verdict() {
        let at = |baseline: usize, candidate: usize| {
            judged(
                observed(
                    "GET /",
                    (10_000, 10_000 - baseline as u64),
                    (10_000, 10_000 - candidate as u64),
                    &vec![10; baseline],
                    &vec![10; candidate],
                ),
                Some("20"),
            )
        };
        assert_eq!(rate_warnings(&at(72, 72)), []);
        assert_eq!(rate_warnings(&at(71, 72)), [Warning::FewSpansForP95]);
        assert_eq!(rate_warnings(&at(72, 71)), [Warning::FewSpansForP95]);
        assert_eq!(at(71, 72).latency, Some(Latency::Pass(p95s(10, 10))));
        let without_limit = judged(
            observed("GET /", (100, 0), (100, 0), &[10; 3], &[10; 3]),
            None,
        );
        assert_eq!(rate_warnings(&without_limit), []);
    }

    #[test]
    fn the_few_spans_warning_follows_the_warnings_of_the_rate() {
        let verdict = judge_routes(
            vec![observed("GET /", (100, 0), (100, 0), &[10; 10], &[10; 10])],
            NonZeroU64::new(100).unwrap(),
            "0.5".parse().unwrap(),
            Some("20".parse().unwrap()),
        )
        .remove(0)
        .verdict
        .clone();
        let Verdict::Pass { resolution, .. } = verdict else {
            panic!()
        };
        assert_eq!(
            resolution.warnings,
            [
                Warning::AllowanceBelowResolution,
                Warning::AllowanceWithinChance,
                Warning::FewSpansForP95
            ]
        );
    }

    #[test]
    fn the_p95_rule_needs_72_spans_for_the_largest_one_to_bound_the_p95() {
        let below = |n: i32| 0.95f64.powi(n) <= 0.025;
        assert!(!below(P95_SPANS as i32 - 1));
        assert!(below(P95_SPANS as i32));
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
    use std::collections::BTreeSet;

    use proptest::prelude::*;
    use proptest::test_runner::Config;

    use super::*;
    use crate::domain::allowances;

    const MAX_COUNT: u64 = 100_000;
    const DIVISORS_OF_10000: [u64; 25] = [
        1, 2, 4, 5, 8, 10, 16, 20, 25, 40, 50, 80, 100, 125, 200, 250, 400, 500, 625, 1000, 1250,
        2000, 2500, 5000, 10000,
    ];

    fn config() -> Config {
        Config {
            failure_persistence: None,
            ..Config::default()
        }
    }

    fn tally(revision: &str, observed: u64, http_5xx: u64) -> RevisionTally {
        RevisionTally {
            revision: revision.parse().unwrap(),
            observed,
            http_5xx,
        }
    }

    fn counts(max: u64) -> impl Strategy<Value = (u64, u64)> {
        (1..=max).prop_flat_map(|observed| (Just(observed), 0..=observed))
    }

    fn hundredths(value: u64) -> MaxDeltaPp {
        allowances::text((value, 2)).parse().unwrap()
    }

    fn at_most(a: u128, b: u128, c: u128, d: u128) -> bool {
        let (a_whole, a_rest) = (a / b, a % b);
        let (c_whole, c_rest) = (c / d, c % d);
        if a_whole != c_whole {
            return a_whole < c_whole;
        }
        if a_rest == 0 {
            return true;
        }
        if c_rest == 0 {
            return false;
        }
        at_most(d, c_rest, b, a_rest)
    }

    fn within_allowance(
        (bn, b5): (u64, u64),
        (cn, c5): (u64, u64),
        (mantissa, fraction_digits): (u64, u32),
    ) -> bool {
        let rise = u128::from(c5) * u128::from(bn);
        let fall = u128::from(b5) * u128::from(cn);
        if rise <= fall {
            return true;
        }
        at_most(
            rise - fall,
            u128::from(bn) * u128::from(cn),
            u128::from(mantissa),
            10u128.pow(fraction_digits + 2),
        )
    }

    fn exact_judge(
        baseline: (u64, u64),
        candidate: (u64, u64),
        expected: u64,
        allowance: (u64, u32),
    ) -> &'static str {
        if baseline.1 > baseline.0
            || candidate.1 > candidate.0
            || baseline.0 < expected
            || candidate.0 < expected
        {
            "inconclusive"
        } else if within_allowance(baseline, candidate, allowance) {
            "pass"
        } else {
            "regression"
        }
    }

    fn smallest_passing_mantissa(
        baseline: (u64, u64),
        candidate: (u64, u64),
        fraction_digits: u32,
    ) -> Option<u64> {
        let passes = |mantissa| within_allowance(baseline, candidate, (mantissa, fraction_digits));
        if !passes(u64::MAX) {
            return None;
        }
        let (mut low, mut high) = (0u64, u64::MAX);
        while low < high {
            let middle = low + (high - low) / 2;
            if passes(middle) {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        Some(low)
    }

    fn any_counts() -> impl Strategy<Value = (u64, u64)> {
        prop_oneof![
            counts(MAX_COUNT),
            counts(u64::MAX),
            (1..=u64::MAX, any::<u64>()),
        ]
    }

    fn kind(verdict: &Verdict) -> &'static str {
        match verdict {
            Verdict::Pass { .. } => "pass",
            Verdict::Regression { .. } => "regression",
            Verdict::Inconclusive { .. } => "inconclusive",
        }
    }

    fn outcome(verdict: &Verdict) -> (&'static str, f64) {
        (kind(verdict), delta(verdict).unwrap())
    }

    fn rank(verdict: &Verdict) -> u8 {
        match verdict {
            Verdict::Pass { .. } => 0,
            Verdict::Regression { .. } => 1,
            Verdict::Inconclusive { .. } => 2,
        }
    }

    fn delta(verdict: &Verdict) -> Option<f64> {
        match verdict {
            Verdict::Pass { delta_pp, .. } | Verdict::Regression { delta_pp, .. } => {
                Some(*delta_pp)
            }
            Verdict::Inconclusive { .. } => None,
        }
    }

    fn run(
        (bn, b5): (u64, u64),
        (cn, c5): (u64, u64),
        expected: u64,
        allowance: MaxDeltaPp,
    ) -> Verdict {
        judge(
            &tally("base", bn, b5),
            &tally("cand", cn, c5),
            NonZeroU64::new(expected).unwrap(),
            allowance,
        )
    }

    const SMALL_COUNT: u64 = 300;

    fn resolution_of(
        (bn, b5): (u64, u64),
        (cn, c5): (u64, u64),
        allowance: (u64, u32),
    ) -> Resolution {
        match run(
            (bn, b5),
            (cn, c5),
            1,
            allowances::text(allowance).parse().unwrap(),
        ) {
            Verdict::Pass { resolution, .. } | Verdict::Regression { resolution, .. } => resolution,
            verdict @ Verdict::Inconclusive { .. } => panic!("{verdict:?}"),
        }
    }

    fn holds(resolution: &Resolution, warning: Warning) -> bool {
        resolution.warnings.contains(&warning)
    }

    fn interval_sides(
        (bn, b5): (u64, u64),
        (cn, c5): (u64, u64),
        (mantissa, fraction_digits): (u64, u32),
    ) -> (bool, bool) {
        assert!(bn.max(cn) <= SMALL_COUNT && fraction_digits <= 4);
        let (xb, nb) = (i128::from(b5) + 1, i128::from(bn) + 2);
        let (xc, nc) = (i128::from(c5) + 1, i128::from(cn) + 2);
        let scale = 10i128.pow(fraction_digits + 2);
        let allowance = i128::from(mantissa);
        let above = xc * nb * scale - xb * nc * scale - allowance * nc * nb;
        let spread = xc * (nc - xc) * nb.pow(3) + xb * (nb - xb) * nc.pow(3);
        let squared = 625 * above * above * nc * nb;
        let reach = 2401 * spread * scale * scale;
        let at_most = above <= 0 || squared <= reach;
        let over = allowance < scale && (above >= 0 || squared < reach);
        (at_most, over)
    }

    fn expected_chance(baseline: (u64, u64), candidate: (u64, u64), allowance: (u64, u32)) -> bool {
        let (at_most, over) = interval_sides(baseline, candidate, allowance);
        at_most && over
    }

    fn first_mantissa(fraction_digits: u32, side: impl Fn(u64) -> bool) -> u64 {
        let (mut low, mut high) = (0u64, 2 * 10u64.pow(fraction_digits + 2));
        while low < high {
            let middle = low + (high - low) / 2;
            if side(middle) {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        low
    }

    fn small_counts() -> impl Strategy<Value = (u64, u64)> {
        counts(SMALL_COUNT)
    }

    fn counts_for_warnings() -> impl Strategy<Value = (u64, u64)> {
        prop_oneof![
            counts(30),
            small_counts(),
            (1..=SMALL_COUNT).prop_flat_map(|observed| (Just(observed), 0..=observed / 10)),
        ]
    }

    fn allowances_up_to_120_points() -> impl Strategy<Value = (u64, u32)> {
        (0u32..=2).prop_flat_map(|fraction_digits| {
            (
                0..=12 * 10u64.pow(fraction_digits + 1),
                Just(fraction_digits),
            )
        })
    }

    fn wide() -> impl Strategy<Value = Wide> {
        any::<u128>().prop_map(Wide::of)
    }

    fn failures() -> impl Strategy<Value = Vec<ServerSpan>> {
        let span =
            (0u8..6, 0u8..4, 500u16..=599).prop_map(|(trace, span, http_status)| ServerSpan {
                trace_id: format!("{trace:032x}").parse().unwrap(),
                span_id: format!("{span:016x}").parse().unwrap(),
                revision: "cand".parse().unwrap(),
                http_status: HttpStatus::try_from(http_status).unwrap(),
                duration_ns: None,
            });
        proptest::collection::vec(span, 0..12).prop_map(|spans| {
            let mut seen = BTreeSet::new();
            spans
                .into_iter()
                .filter(|s| seen.insert((s.trace_id.clone(), s.span_id.clone())))
                .collect()
        })
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn judge_agrees_with_exact_rational_arithmetic(
            baseline in any_counts(),
            candidate in any_counts(),
            expected in prop_oneof![1..=MAX_COUNT, 1..=u64::MAX],
            allowance in allowances::valid(),
        ) {
            let verdict = run(baseline, candidate, expected, allowances::text(allowance).parse().unwrap());
            prop_assert_eq!(kind(&verdict), exact_judge(baseline, candidate, expected, allowance));
            if let Some(delta) = delta(&verdict) {
                let ((bn, b5), (cn, c5)) = (baseline, candidate);
                let (bn, b5, cn, c5) = (u128::from(bn), u128::from(b5), u128::from(cn), u128::from(c5));
                prop_assert!(delta.is_finite(), "delta {delta}");
                prop_assert_eq!(delta > 0.0, !at_most(c5, cn, b5, bn), "delta {}", delta);
                prop_assert_eq!(delta < 0.0, !at_most(b5, bn, c5, cn), "delta {}", delta);
            }
        }

        #[test]
        fn judge_agrees_with_exact_rational_arithmetic_near_the_allowance(
            baseline in prop_oneof![counts(MAX_COUNT), counts(u64::MAX)],
            candidate in prop_oneof![counts(MAX_COUNT), counts(u64::MAX)],
            fraction_digits in 0u32..=9,
            offset in -2i64..=2,
        ) {
            let smallest = smallest_passing_mantissa(baseline, candidate, fraction_digits);
            prop_assume!(smallest.is_some());
            let Some(mantissa) = smallest.and_then(|m| m.checked_add_signed(offset)) else {
                return Ok(());
            };
            let allowance = (mantissa, fraction_digits);
            let verdict = run(baseline, candidate, 1, allowances::text(allowance).parse().unwrap());
            prop_assert_eq!(kind(&verdict), exact_judge(baseline, candidate, 1, allowance));
        }

        #[test]
        fn fewer_spans_than_expected_on_either_side_is_inconclusive(
            short in 0u64..MAX_COUNT,
            other in 0u64..=2 * MAX_COUNT,
            missing in 1u64..=MAX_COUNT,
            failed_short in 0u64..=MAX_COUNT,
            failed_other in 0u64..=MAX_COUNT,
            short_is_candidate in any::<bool>(),
            allowance in 0u64..=10_000,
        ) {
            let expected = short + missing;
            let short_side = (short, failed_short.min(short));
            let other_side = (other, failed_other.min(other));
            let (baseline, candidate) = if short_is_candidate {
                (other_side, short_side)
            } else {
                (short_side, other_side)
            };
            prop_assert_eq!(
                run(baseline, candidate, expected, hundredths(allowance)),
                Verdict::Inconclusive { reason: InconclusiveReason::InsufficientSpans }
            );
        }

        #[test]
        fn an_increase_equal_to_the_allowance_passes(
            bn in proptest::sample::select(&DIVISORS_OF_10000[..]),
            cn in proptest::sample::select(&DIVISORS_OF_10000[..]),
            b5_share in 0.0f64..=1.0,
            c5_share in 0.0f64..=1.0,
        ) {
            let b5 = (b5_share * bn as f64) as u64;
            let c5 = (c5_share * cn as f64) as u64;
            let baseline_hundredths = b5 * (10_000 / bn);
            let candidate_hundredths = c5 * (10_000 / cn);
            prop_assume!(candidate_hundredths >= baseline_hundredths);
            let allowance = candidate_hundredths - baseline_hundredths;
            let verdict = run((bn, b5), (cn, c5), 1, hundredths(allowance));
            prop_assert_eq!(outcome(&verdict), ("pass", allowance as f64 / 100.0));
        }

        #[test]
        fn a_whole_number_delta_is_reported_exactly(
            n in 1u64..=MAX_COUNT,
            b5 in 0u64..=100,
            c5 in 0u64..=100,
        ) {
            let scale = n.div_ceil(100).max(1) * 100;
            let verdict = run((scale, b5 * scale / 100), (scale, c5 * scale / 100), 1, hundredths(0));
            prop_assert_eq!(delta(&verdict), Some(c5 as f64 - b5 as f64));
        }

        #[test]
        fn another_candidate_failure_never_improves_the_verdict(
            baseline in counts(MAX_COUNT),
            candidate in counts(MAX_COUNT).prop_filter("room for a failure", |(n, f)| f < n),
            expected in 1..=MAX_COUNT,
            allowance in 0u64..=10_000,
        ) {
            let (cn, c5) = candidate;
            let before = run(baseline, candidate, expected, hundredths(allowance));
            let after = run(baseline, (cn, c5 + 1), expected, hundredths(allowance));
            prop_assert!(rank(&after) >= rank(&before), "{before:?} then {after:?}");
            if let (Some(before), Some(after)) = (delta(&before), delta(&after)) {
                prop_assert!(after > before, "delta {before} then {after}");
            }
        }

        #[test]
        fn another_baseline_failure_never_worsens_the_verdict(
            baseline in counts(MAX_COUNT).prop_filter("room for a failure", |(n, f)| f < n),
            candidate in counts(MAX_COUNT),
            expected in 1..=MAX_COUNT,
            allowance in 0u64..=10_000,
        ) {
            let (bn, b5) = baseline;
            let before = run(baseline, candidate, expected, hundredths(allowance));
            let after = run((bn, b5 + 1), candidate, expected, hundredths(allowance));
            prop_assert_eq!(kind(&before) == "inconclusive", kind(&after) == "inconclusive");
            prop_assert!(rank(&after) <= rank(&before), "{before:?} then {after:?}");
            if let (Some(before), Some(after)) = (delta(&before), delta(&after)) {
                prop_assert!(after < before, "delta {before} then {after}");
            }
        }

        #[test]
        fn the_warnings_agree_with_exact_rational_arithmetic(
            baseline in counts_for_warnings(),
            candidate in counts_for_warnings(),
            allowance in allowances_up_to_120_points(),
        ) {
            let resolution = resolution_of(baseline, candidate, allowance);
            prop_assert_eq!(
                holds(&resolution, Warning::AllowanceWithinChance),
                expected_chance(baseline, candidate, allowance)
            );
            let (mantissa, fraction_digits) = allowance;
            prop_assert_eq!(
                holds(&resolution, Warning::AllowanceBelowResolution),
                !at_most(100, u128::from(candidate.0), u128::from(mantissa), 10u128.pow(fraction_digits))
            );
        }

        #[test]
        fn the_chance_warning_agrees_with_exact_arithmetic_at_both_ends_of_the_interval(
            baseline in small_counts(),
            candidate in small_counts(),
            fraction_digits in 0u32..=4,
            offset in -2i64..=2,
        ) {
            let lower = first_mantissa(fraction_digits, |m| interval_sides(baseline, candidate, (m, fraction_digits)).0);
            let upper = first_mantissa(fraction_digits, |m| !interval_sides(baseline, candidate, (m, fraction_digits)).1);
            for end in [lower, upper] {
                let Some(mantissa) = end.checked_add_signed(offset) else {
                    continue;
                };
                let allowance = (mantissa, fraction_digits);
                prop_assert_eq!(
                    holds(&resolution_of(baseline, candidate, allowance), Warning::AllowanceWithinChance),
                    expected_chance(baseline, candidate, allowance),
                    "{:?}", allowance
                );
            }
        }

        #[test]
        fn the_resolution_warning_is_exact_for_valid_counts(
            baseline in counts(u64::MAX),
            candidate in counts(u64::MAX),
            allowance in allowances::valid(),
        ) {
            let resolution = resolution_of(baseline, candidate, allowance);
            let (mantissa, fraction_digits) = allowance;
            let below = !at_most(100, u128::from(candidate.0), u128::from(mantissa), 10u128.pow(fraction_digits));
            prop_assert_eq!(holds(&resolution, Warning::AllowanceBelowResolution), below);
            let steps = resolution.per_failure_pp * candidate.0 as f64;
            prop_assert!((steps - 100.0).abs() <= 1e-12, "{} per failure", resolution.per_failure_pp);
        }

        #[test]
        fn the_interval_shown_agrees_with_the_chance_warning_away_from_its_ends(
            baseline in prop_oneof![counts(MAX_COUNT), counts(u64::MAX)],
            candidate in prop_oneof![counts(MAX_COUNT), counts(u64::MAX)],
            allowance in allowances::valid(),
        ) {
            let resolution = resolution_of(baseline, candidate, allowance);
            let (low, high) = resolution.interval_pp;
            prop_assert!((-100.0..=100.0).contains(&low) && low <= high && high <= 100.0, "{low} {high}");
            let delta = allowances::text(allowance).parse::<f64>().unwrap();
            let chance = holds(&resolution, Warning::AllowanceWithinChance);
            const MARGIN: f64 = 1e-9;
            if low + MARGIN < delta && delta < high - MARGIN {
                prop_assert!(chance, "{delta} inside {low} {high}");
            }
            if delta < low - MARGIN || delta > high + MARGIN {
                prop_assert!(!chance, "{delta} outside {low} {high}");
            }
        }

        #[test]
        fn a_warning_never_changes_the_verdict(
            baseline in counts(100),
            candidate in counts(100),
            fraction_digits in 0u32..=9,
            share in 0.0f64..1.0,
            expected in 1u64..=100,
        ) {
            let below = 10u64.pow(fraction_digits + 2).div_ceil(candidate.0);
            let mantissa = (share * below as f64) as u64;
            let allowance = (mantissa.min(below - 1), fraction_digits);
            let verdict = run(baseline, candidate, expected, allowances::text(allowance).parse().unwrap());
            prop_assert_eq!(kind(&verdict), exact_judge(baseline, candidate, expected, allowance));
            if let Verdict::Pass { resolution, .. } | Verdict::Regression { resolution, .. } = verdict {
                prop_assert!(holds(&resolution, Warning::AllowanceBelowResolution));
            }
        }

        #[test]
        fn wide_numbers_below_two_to_the_128_agree_with_u128(a in any::<u64>(), b in any::<u64>(), c in any::<u128>()) {
            let (a, b) = (u128::from(a), u128::from(b));
            prop_assert_eq!(Wide::of(a).times(Wide::of(b)), Wide::of(a * b));
            prop_assert_eq!(Wide::of(c / 2).plus(Wide::of(a)), Wide::of(c / 2 + a));
            prop_assert_eq!(Wide::of(c.max(a)).minus(Wide::of(c.min(a))), Wide::of(c.max(a) - c.min(a)));
            prop_assert_eq!(Wide::of(c).cmp(&Wide::of(a)), c.cmp(&a));
        }

        #[test]
        fn wide_numbers_multiply_add_and_subtract_like_integers(a in wide(), b in wide(), c in wide()) {
            prop_assert_eq!(a.times(b).times(c), a.times(b.times(c)));
            prop_assert_eq!(a.times(b.plus(c)), a.times(b).plus(a.times(c)));
            prop_assert_eq!(a.times(b).plus(c).minus(c), a.times(b));
            prop_assert_eq!(a.times(c).cmp(&b.times(c)), if c == Wide::of(0) { Ordering::Equal } else { a.cmp(&b) });
        }

        #[test]
        fn evidence_is_the_smallest_three_failures_by_trace_id(spans in failures()) {
            let got = evidence(spans.clone());
            prop_assert_eq!(got.len(), spans.len().min(MAX_EVIDENCE));
            prop_assert!(got.windows(2).all(|w| matches!(w, [a, b] if a.trace_id <= b.trace_id)));
            for item in &got {
                prop_assert!(spans.iter().any(|s| s.trace_id == item.trace_id && s.http_status == item.http_status));
            }
            if let Some(last) = got.last() {
                let smaller_in_input = spans.iter().filter(|s| s.trace_id < last.trace_id).count();
                let smaller_in_evidence = got.iter().filter(|e| e.trace_id < last.trace_id).count();
                prop_assert_eq!(smaller_in_input, smaller_in_evidence);
            }
        }

        #[test]
        fn a_run_of_routes_is_a_regression_if_any_is_else_inconclusive_if_any_is_else_a_pass(
            (verdicts, shuffled) in proptest::collection::vec(
                (counts(200), counts(200), 1..=200u64, 0..=2000u64),
                0..8,
            )
            .prop_map(|runs| {
                runs.into_iter()
                    .map(|((bn, b5), (cn, c5), expected, allowance)| {
                        judge(
                            &tally("base", bn, b5),
                            &tally("cand", cn, c5),
                            NonZeroU64::new(expected).unwrap(),
                            hundredths(allowance),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .prop_flat_map(|verdicts| (Just(verdicts.clone()), Just(verdicts).prop_shuffle())),
        ) {
            let any = |kind: Kind| verdicts.iter().any(|v| v.kind() == kind);
            let want = if any(Kind::Regression) {
                Kind::Regression
            } else if any(Kind::Inconclusive) {
                Kind::Inconclusive
            } else {
                Kind::Pass
            };
            prop_assert_eq!(worst(verdicts.iter().map(Verdict::kind)), want);
            prop_assert_eq!(worst(shuffled.iter().map(Verdict::kind)), want);
            prop_assert!(verdicts.iter().all(|v| v.kind() <= want));
        }

        #[test]
        fn evidence_does_not_depend_on_the_order_of_the_failures(
            (spans, shuffled) in failures().prop_flat_map(|s| (Just(s.clone()), Just(s).prop_shuffle())),
        ) {
            prop_assert_eq!(evidence(spans), evidence(shuffled));
        }
    }

    fn limit(allowance: (u64, u32)) -> MaxP95IncreasePct {
        allowances::text(allowance).parse().unwrap()
    }

    fn duration_values() -> impl Strategy<Value = Vec<u64>> {
        prop_oneof![
            proptest::collection::vec(0u64..50, 0..300),
            proptest::collection::vec(any::<u64>(), 0..300),
        ]
    }

    fn p95_of(values: &[u64]) -> Option<u64> {
        p95(&Durations::from(values.to_vec()))
    }

    /// The candidate p95 just at and just past the limit, for a baseline p95 above 0: `at` is
    /// the largest p95 within `limit` of `baseline`.
    fn at_the_limit() -> impl Strategy<Value = (u64, u64, (u64, u32))> {
        (1u64..=1_000_000_000, 0u64..=10_000_000, 0u32..=9).prop_map(
            |(baseline, mantissa, fraction_digits)| {
                let scale = 10u128.pow(fraction_digits + 2);
                let at = u128::from(baseline) * (scale + u128::from(mantissa)) / scale;
                (
                    baseline,
                    u64::try_from(at).unwrap(),
                    (mantissa, fraction_digits),
                )
            },
        )
    }

    fn rate_and_durations() -> impl Strategy<Value = RouteObservation> {
        (
            any_counts(),
            any_counts(),
            duration_values(),
            duration_values(),
        )
            .prop_map(
                |((bn, b5), (cn, c5), baseline, candidate)| RouteObservation {
                    route: "GET /".parse().unwrap(),
                    observation: crate::domain::Observation {
                        baseline: tally("base", bn, b5),
                        candidate: tally("cand", cn, c5),
                        candidate_failures: Vec::new(),
                        baseline_durations: Durations::from(baseline),
                        candidate_durations: Durations::from(candidate),
                    },
                },
            )
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn the_p95_is_the_smallest_duration_at_or_above_95_percent_of_the_durations(
            values in duration_values(),
        ) {
            let n = values.len() as u128;
            match p95_of(&values) {
                None => prop_assert!(values.is_empty()),
                Some(p95) => {
                    let at_most = values.iter().filter(|&&v| v <= p95).count() as u128;
                    let below = values.iter().filter(|&&v| v < p95).count() as u128;
                    prop_assert!(values.contains(&p95));
                    prop_assert!(at_most * 100 >= n * 95);
                    prop_assert!(below * 100 < n * 95);
                }
            }
        }

        #[test]
        fn the_p95_does_not_depend_on_the_order_of_the_durations(
            (values, shuffled) in duration_values().prop_flat_map(|v| (Just(v.clone()), Just(v).prop_shuffle())),
        ) {
            prop_assert_eq!(p95_of(&values), p95_of(&shuffled));
        }

        #[test]
        fn the_latency_is_a_regression_exactly_when_the_rise_is_above_the_limit(
            baseline in duration_values(),
            candidate in duration_values(),
            allowance in allowances::valid(),
        ) {
            let judged = judge_latency(
                &Durations::from(baseline.clone()),
                &Durations::from(candidate.clone()),
                limit(allowance),
            );
            match (p95_of(&baseline), p95_of(&candidate)) {
                (Some(b), Some(c)) => {
                    let (mantissa, fraction_digits) = allowance;
                    let scale = Wide::of(10u128.pow(fraction_digits + 2));
                    let rise = c.checked_sub(b).map(|rise| Wide::of(u128::from(rise)));
                    let above = rise.is_some_and(|rise| {
                        rise.times(scale) > Wide::of(u128::from(mantissa)).times(Wide::of(u128::from(b)))
                    });
                    let p95s = P95s { baseline_ns: b, candidate_ns: c };
                    let want = if above { Latency::Regression(p95s) } else { Latency::Pass(p95s) };
                    prop_assert_eq!(judged, want);
                }
                (b, c) => prop_assert_eq!(
                    judged,
                    Latency::Inconclusive { baseline_p95_ns: b, candidate_p95_ns: c }
                ),
            }
        }

        #[test]
        fn a_candidate_p95_at_the_limit_passes_and_one_nanosecond_more_does_not(
            (baseline, at, allowance) in at_the_limit(),
        ) {
            let judged = |candidate: u64| {
                judge_latency(&Durations::from(vec![baseline]), &Durations::from(vec![candidate]), limit(allowance)).kind()
            };
            prop_assert_eq!(judged(at), Kind::Pass);
            prop_assert_eq!(judged(at + 1), Kind::Regression);
        }

        #[test]
        fn a_limit_changes_only_the_latency_and_the_warnings_and_never_improves_a_route(
            observation in rate_and_durations(),
            expected in 1u64..=MAX_COUNT,
            delta in allowances::valid(),
            allowance in allowances::valid(),
        ) {
            let judged = |max_p95_increase_pct| {
                judge_routes(
                    vec![observation.clone()],
                    NonZeroU64::new(expected).unwrap(),
                    allowances::text(delta).parse().unwrap(),
                    max_p95_increase_pct,
                )
                .remove(0)
            };
            let (without, with) = (judged(None), judged(Some(limit(allowance))));
            prop_assert_eq!(without.latency, None);
            prop_assert_eq!(
                &without.verdict,
                &judge(
                    &observation.observation.baseline,
                    &observation.observation.candidate,
                    NonZeroU64::new(expected).unwrap(),
                    allowances::text(delta).parse().unwrap(),
                )
            );
            prop_assert_eq!(without.kind(), without.verdict.kind());
            prop_assert_eq!(with.verdict.kind(), without.verdict.kind());
            prop_assert_eq!(with.latency.is_some(), without.verdict.kind() != Kind::Inconclusive);
            prop_assert_eq!(
                with.kind(),
                worst([with.verdict.kind()].into_iter().chain(with.latency.map(|l| l.kind())))
            );
            prop_assert!(with.kind() >= without.kind());
            let warnings = |verdict: &Verdict| match verdict {
                Verdict::Pass { resolution, .. } | Verdict::Regression { resolution, .. } => resolution.warnings.clone(),
                Verdict::Inconclusive { .. } => Vec::new(),
            };
            let mut want = warnings(&without.verdict);
            let fewest = observation.observation.baseline_durations.as_slice().len()
                .min(observation.observation.candidate_durations.as_slice().len());
            if with.latency.is_some_and(|l| l.kind() != Kind::Inconclusive) && fewest < P95_SPANS {
                want.push(Warning::FewSpansForP95);
            }
            prop_assert_eq!(warnings(&with.verdict), want);
            prop_assert_eq!(
                with.regressions().contains(&Check::P95Latency),
                with.latency.is_some_and(|l| l.kind() == Kind::Regression)
            );
            prop_assert_eq!(
                with.regressions().contains(&Check::Http5xxRate),
                with.verdict.kind() == Kind::Regression
            );
        }
    }
}
