use std::num::NonZeroU64;

use crate::domain::{MaxDeltaPp, RevisionTally, ServerSpan, TraceId};

pub const MAX_EVIDENCE: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub trace_id: TraceId,
    pub http_status: u16,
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

fn delta_pp(baseline: &RevisionTally, candidate: &RevisionTally) -> f64 {
    let (b5, bn) = (i128::from(baseline.http_5xx), i128::from(baseline.observed));
    let (c5, cn) = (
        i128::from(candidate.http_5xx),
        i128::from(candidate.observed),
    );
    ((c5 * bn - b5 * cn) * 100) as f64 / (bn * cn) as f64
}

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
    let delta_pp = delta_pp(baseline, candidate);
    if delta_pp <= max_delta_pp.nearest_f64() {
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
            http_status: status,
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
            .map(|e| (e.trace_id.as_str().to_owned(), e.http_status))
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
        format!("{}.{:02}", value / 100, value % 100)
            .parse()
            .unwrap()
    }

    fn exact_judge(
        (bn, b5): (u64, u64),
        (cn, c5): (u64, u64),
        expected: u64,
        allowance_hundredths: u64,
    ) -> &'static str {
        if bn < expected || cn < expected {
            return "inconclusive";
        }
        let delta_times_den =
            (i128::from(c5) * i128::from(bn) - i128::from(b5) * i128::from(cn)) * 100 * 100;
        let allowance_times_den =
            i128::from(allowance_hundredths) * i128::from(bn) * i128::from(cn);
        if delta_times_den <= allowance_times_den {
            "pass"
        } else {
            "regression"
        }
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
                http_status,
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
            baseline in counts(MAX_COUNT),
            candidate in counts(MAX_COUNT),
            expected in 1..=MAX_COUNT,
            allowance in 0u64..=10_000,
        ) {
            let verdict = run(baseline, candidate, expected, hundredths(allowance));
            prop_assert_eq!(kind(&verdict), exact_judge(baseline, candidate, expected, allowance));
        }

        #[test]
        fn judge_agrees_with_exact_rational_arithmetic_near_the_allowance(
            baseline in counts(MAX_COUNT),
            candidate in counts(MAX_COUNT),
            expected in 1..=MAX_COUNT,
            offset in -3i128..=3,
        ) {
            let (bn, b5) = baseline;
            let (cn, c5) = candidate;
            let delta_hundredths = (i128::from(c5) * i128::from(bn)
                - i128::from(b5) * i128::from(cn))
                * 10_000
                / (i128::from(bn) * i128::from(cn));
            let allowance = u64::try_from((delta_hundredths + offset).max(0)).unwrap();
            let verdict = run(baseline, candidate, expected.min(bn).min(cn), hundredths(allowance));
            prop_assert_eq!(
                kind(&verdict),
                exact_judge(baseline, candidate, expected.min(bn).min(cn), allowance)
            );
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
