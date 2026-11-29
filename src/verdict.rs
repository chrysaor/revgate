use std::num::NonZeroU64;

use crate::domain::{HttpStatus, MaxDeltaPp, RevisionTally, ServerSpan, TraceId};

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

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Pass { delta_pp: f64 },
    Regression { delta_pp: f64 },
    Inconclusive { reason: InconclusiveReason },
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
    if within_allowance {
        Verdict::Pass { delta_pp }
    } else {
        Verdict::Regression { delta_pp }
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

    #[test]
    fn increase_equal_to_the_allowance_passes() {
        let verdict = run(tally("base", 100, 0), tally("cand", 100, 5));
        assert_eq!(verdict, Verdict::Pass { delta_pp: 5.0 });
    }

    #[test]
    fn increase_equal_to_the_allowance_passes_when_the_rates_are_not_exact_in_binary() {
        let verdict = judge(
            &tally("base", 30, 7),
            &tally("cand", 30, 10),
            NonZeroU64::new(30).unwrap(),
            "10".parse().unwrap(),
        );
        assert_eq!(verdict, Verdict::Pass { delta_pp: 10.0 });
    }

    #[test]
    fn increase_just_over_the_allowance_is_a_regression() {
        let verdict = run(tally("base", 100, 0), tally("cand", 100, 6));
        assert_eq!(verdict, Verdict::Regression { delta_pp: 6.0 });
    }

    #[test]
    fn an_increase_equal_to_an_allowance_that_is_not_exact_in_binary_passes() {
        let verdict = judge(
            &tally("base", 1000, 0),
            &tally("cand", 1000, 3),
            NonZeroU64::new(1000).unwrap(),
            "0.3".parse().unwrap(),
        );
        assert_eq!(verdict, Verdict::Pass { delta_pp: 0.3 });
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
        assert_eq!(at, Verdict::Pass { delta_pp: 1e-7 });
        assert_eq!(below, Verdict::Regression { delta_pp: 1e-7 });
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
        assert_eq!(at, Verdict::Pass { delta_pp: 100.0 });
        assert_eq!(below, Verdict::Regression { delta_pp: 100.0 });
    }

    #[test]
    fn a_decrease_is_a_negative_delta_and_passes() {
        let verdict = run(tally("base", 100, 8), tally("cand", 100, 4));
        assert_eq!(verdict, Verdict::Pass { delta_pp: -4.0 });
    }

    #[test]
    fn baseline_failures_are_subtracted() {
        let verdict = run(tally("base", 100, 8), tally("cand", 100, 12));
        assert_eq!(verdict, Verdict::Pass { delta_pp: 4.0 });
    }

    #[test]
    fn rates_use_observed_counts_not_the_expected_count() {
        let verdict = run(tally("base", 200, 0), tally("cand", 100, 5));
        assert_eq!(verdict, Verdict::Pass { delta_pp: 5.0 });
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

    fn rank(verdict: &Verdict) -> u8 {
        match verdict {
            Verdict::Pass { .. } => 0,
            Verdict::Regression { .. } => 1,
            Verdict::Inconclusive { .. } => 2,
        }
    }

    fn delta(verdict: &Verdict) -> Option<f64> {
        match verdict {
            Verdict::Pass { delta_pp } | Verdict::Regression { delta_pp } => Some(*delta_pp),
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
            prop_assert_eq!(verdict, Verdict::Pass { delta_pp: allowance as f64 / 100.0 });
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
        fn evidence_does_not_depend_on_the_order_of_the_failures(
            (spans, shuffled) in failures().prop_flat_map(|s| (Just(s.clone()), Just(s).prop_shuffle())),
        ) {
            prop_assert_eq!(evidence(spans), evidence(shuffled));
        }
    }
}
