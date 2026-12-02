use std::cmp::Ordering;
use std::num::NonZeroU64;

use crate::domain::{
    HttpStatus, MaxDeltaPp, RevisionTally, Route, RouteObservation, ServerSpan, TraceId,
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
}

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

/// The kind of a run of several routes: the worst kind of its verdicts, so one regression
/// makes the run a regression, and otherwise one inconclusive route makes it inconclusive.
/// No verdict is a pass.
pub fn worst<'a>(verdicts: impl IntoIterator<Item = &'a Verdict>) -> Kind {
    verdicts
        .into_iter()
        .map(Verdict::kind)
        .fold(Kind::Pass, Kind::max)
}

/// The verdict of one route and the counts and evidence that it rests on.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteVerdict {
    pub route: Route,
    pub verdict: Verdict,
    pub baseline: RevisionTally,
    pub candidate: RevisionTally,
    pub evidence: Vec<Evidence>,
}

/// Judges each route on its own spans with the same expected count and allowance, in the
/// order of the routes.
pub fn judge_routes(
    observations: Vec<RouteObservation>,
    expected_per_revision: NonZeroU64,
    max_delta_pp: MaxDeltaPp,
) -> Vec<RouteVerdict> {
    observations
        .into_iter()
        .map(|RouteObservation { route, observation }| RouteVerdict {
            verdict: judge(
                &observation.baseline,
                &observation.candidate,
                expected_per_revision,
                max_delta_pp,
            ),
            route,
            baseline: observation.baseline,
            candidate: observation.candidate,
            evidence: evidence(observation.candidate_failures),
        })
        .collect()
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
    if !baseline.is_sufficient(expected_per_revision)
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

    fn failure(trace: char, status: u16) -> ServerSpan {
        ServerSpan {
            trace_id: trace.to_string().repeat(32).parse().unwrap(),
            span_id: "0".repeat(16).parse().unwrap(),
            revision: "cand".parse().unwrap(),
            http_status: HttpStatus::try_from(status).unwrap(),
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

    fn readme_table() -> String {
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
    fn the_readme_table_of_request_counts_is_the_count_that_resolves_each_allowance() {
        let table = readme_table();
        assert!(
            include_str!("../README.md").contains(&table),
            "README.md needs this table:\n{table}"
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
        assert_eq!(worst([&pass, &regression, &short]), Kind::Regression);
        assert_eq!(worst([&short, &regression]), Kind::Regression);
        assert_eq!(worst([&regression, &pass]), Kind::Regression);
        assert_eq!(worst([&pass, &short, &pass]), Kind::Inconclusive);
        assert_eq!(worst([&short, &pass]), Kind::Inconclusive);
        assert_eq!(worst([&pass, &pass]), Kind::Pass);
        assert_eq!(worst([] as [&Verdict; 0]), Kind::Pass);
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
        if baseline.0 < expected || candidate.0 < expected {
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
        fn the_resolution_warning_is_exact_for_any_counts(
            baseline in any_counts(),
            candidate in any_counts(),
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
            prop_assert_eq!(worst(&verdicts), want);
            prop_assert_eq!(worst(&shuffled), want);
            prop_assert!(verdicts.iter().all(|v| v.kind() <= want));
        }

        #[test]
        fn evidence_does_not_depend_on_the_order_of_the_failures(
            (spans, shuffled) in failures().prop_flat_map(|s| (Just(s.clone()), Just(s).prop_shuffle())),
        ) {
            prop_assert_eq!(evidence(spans), evidence(shuffled));
        }
    }
}
