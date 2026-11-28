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
    Pass {
        delta_pp: f64,
    },
    Regression {
        delta_pp: f64,
        evidence: Vec<Evidence>,
    },
    Inconclusive {
        reason: InconclusiveReason,
    },
}

fn http_5xx_pct(tally: &RevisionTally) -> f64 {
    tally.http_5xx as f64 * 100.0 / tally.observed as f64
}

pub fn judge(
    baseline: &RevisionTally,
    candidate: &RevisionTally,
    expected_per_revision: NonZeroU64,
    max_delta_pp: MaxDeltaPp,
    mut candidate_failures: Vec<ServerSpan>,
) -> Verdict {
    if !baseline.is_sufficient(expected_per_revision)
        || !candidate.is_sufficient(expected_per_revision)
    {
        return Verdict::Inconclusive {
            reason: InconclusiveReason::InsufficientSpans,
        };
    }
    let delta_pp = http_5xx_pct(candidate) - http_5xx_pct(baseline);
    if delta_pp <= max_delta_pp.get() {
        return Verdict::Pass { delta_pp };
    }
    candidate_failures.sort_by(|a, b| (&a.trace_id, &a.span_id).cmp(&(&b.trace_id, &b.span_id)));
    let evidence = candidate_failures
        .into_iter()
        .take(MAX_EVIDENCE)
        .map(|span| Evidence {
            trace_id: span.trace_id,
            http_status: span.http_status,
        })
        .collect();
    Verdict::Regression { delta_pp, evidence }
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

    fn run(
        baseline: RevisionTally,
        candidate: RevisionTally,
        failures: Vec<ServerSpan>,
    ) -> Verdict {
        judge(
            &baseline,
            &candidate,
            NonZeroU64::new(100).unwrap(),
            "5".parse().unwrap(),
            failures,
        )
    }

    #[test]
    fn increase_equal_to_the_allowance_passes() {
        let verdict = run(tally("base", 100, 0), tally("cand", 100, 5), vec![]);
        assert_eq!(verdict, Verdict::Pass { delta_pp: 5.0 });
    }

    #[test]
    fn increase_just_over_the_allowance_is_a_regression() {
        let verdict = run(tally("base", 100, 0), tally("cand", 100, 6), vec![]);
        assert_eq!(
            verdict,
            Verdict::Regression {
                delta_pp: 6.0,
                evidence: vec![]
            }
        );
    }

    #[test]
    fn baseline_failures_are_subtracted() {
        let verdict = run(tally("base", 100, 8), tally("cand", 100, 12), vec![]);
        assert_eq!(verdict, Verdict::Pass { delta_pp: 4.0 });
    }

    #[test]
    fn rates_use_observed_counts_not_the_expected_count() {
        let verdict = run(tally("base", 200, 0), tally("cand", 100, 5), vec![]);
        assert_eq!(verdict, Verdict::Pass { delta_pp: 5.0 });
    }

    #[test]
    fn a_short_candidate_is_inconclusive_even_with_failures() {
        let verdict = run(tally("base", 100, 0), tally("cand", 99, 50), vec![]);
        assert_eq!(
            verdict,
            Verdict::Inconclusive {
                reason: InconclusiveReason::InsufficientSpans
            }
        );
    }

    #[test]
    fn a_short_baseline_is_inconclusive() {
        let verdict = run(tally("base", 80, 0), tally("cand", 100, 0), vec![]);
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
        let Verdict::Regression { evidence, .. } =
            run(tally("base", 100, 0), tally("cand", 100, 10), failures)
        else {
            panic!("expected a regression");
        };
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
