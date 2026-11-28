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
    if delta_pp <= max_delta_pp.get() {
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
