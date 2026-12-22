//! What the app under test answered to the requests of one `send` run, tallied per revision
//! from the `x-revgate-revision` response header.

use std::collections::BTreeMap;

use crate::domain::{HttpStatus, Revision, TraceId};
use crate::verdict::{Evidence, MAX_EVIDENCE};

/// The most revisions that a tally lists. A Deployment with the default
/// `revisionHistoryLimit` of 10 keeps at most 11 ReplicaSets.
pub const MAX_REVISIONS: usize = 16;

/// The response to one request: the trace ID of the `traceparent` that revgate sent, the
/// status, and the revision in the `x-revgate-revision` header, `None` when the header is
/// missing or is not a valid revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub trace_id: TraceId,
    pub status: HttpStatus,
    pub revision: Option<Revision>,
}

/// What one sent request got back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Answered(Answer),
    /// No usable response arrived. The text says why.
    Unanswered(String),
}

/// The responses of one revision, or of the responses without a revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionAnswers {
    pub revision: Option<Revision>,
    pub answered: u64,
    /// The count of each status code.
    pub statuses: BTreeMap<u16, u64>,
    /// At most three 5xx responses, the lowest trace IDs first, as in the evidence of
    /// `compare`.
    pub evidence: Vec<Evidence>,
}

/// The tally of one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendTally {
    pub requested: u64,
    pub sent: u64,
    pub answered: u64,
    /// The revisions in order, then the responses without a revision. At most
    /// `MAX_REVISIONS` revisions, those with the most responses.
    pub revisions: Vec<RevisionAnswers>,
    /// True when more than `MAX_REVISIONS` revisions answered and some are not listed.
    pub truncated: bool,
    /// The error of the first request, in the order they were sent, that got no response.
    pub first_error: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Match {
    Missing,
    Invalid,
    Complete,
}

pub struct Probes(BTreeMap<TraceId, (Revision, HttpStatus)>);

impl Probes {
    pub fn from_answers(requested: u64, outcomes: &[Outcome]) -> Option<Self> {
        let mut replies = BTreeMap::new();
        for outcome in outcomes {
            let Outcome::Answered(answer) = outcome else {
                return None;
            };
            let pair = (answer.revision.clone()?, answer.status);
            if replies.insert(answer.trace_id.clone(), pair).is_some() {
                return None;
            }
        }
        (requested != 0 && requested == replies.len() as u64).then_some(Self(replies))
    }

    pub fn check(
        &self,
        baseline: &Revision,
        candidate: &Revision,
        spans: &[crate::domain::RoutedSpan],
    ) -> Match {
        if self
            .0
            .values()
            .any(|(r, _)| r != baseline && r != candidate)
        {
            return Match::Invalid;
        }
        let mut seen = std::collections::BTreeSet::new();
        for row in spans {
            let span = &row.span;
            let Some((revision, status)) = self.0.get(&span.trace_id) else {
                return Match::Invalid;
            };
            if revision != &span.revision
                || status != &span.http_status
                || !seen.insert(&span.trace_id)
            {
                return Match::Invalid;
            }
        }
        if seen.len() == self.0.len() {
            Match::Complete
        } else {
            Match::Missing
        }
    }
}
impl SendTally {
    /// Tallies the outcomes of the sent requests, in the order they were sent.
    pub fn of(requested: u64, outcomes: &[Outcome]) -> Self {
        let mut groups: BTreeMap<Option<&Revision>, (RevisionAnswers, Vec<Evidence>)> =
            BTreeMap::new();
        let mut answered = 0;
        for outcome in outcomes {
            let Outcome::Answered(answer) = outcome else {
                continue;
            };
            answered += 1;
            let (entry, failures) = groups.entry(answer.revision.as_ref()).or_insert_with(|| {
                let entry = RevisionAnswers {
                    revision: answer.revision.clone(),
                    answered: 0,
                    statuses: BTreeMap::new(),
                    evidence: Vec::new(),
                };
                (entry, Vec::new())
            });
            entry.answered += 1;
            *entry.statuses.entry(answer.status.code()).or_insert(0) += 1;
            if answer.status.is_5xx() {
                failures.push(Evidence {
                    trace_id: answer.trace_id.clone(),
                    http_status: answer.status,
                });
            }
        }
        let unlabeled = groups.remove(&None);
        let mut labeled: Vec<RevisionAnswers> = groups
            .into_values()
            .map(|(entry, failures)| with_evidence(entry, failures))
            .collect();
        let truncated = labeled.len() > MAX_REVISIONS;
        labeled.sort_by(|a, b| {
            b.answered
                .cmp(&a.answered)
                .then(a.revision.cmp(&b.revision))
        });
        labeled.truncate(MAX_REVISIONS);
        labeled.sort_by(|a, b| a.revision.cmp(&b.revision));
        labeled.extend(unlabeled.map(|(entry, failures)| with_evidence(entry, failures)));
        Self {
            requested,
            sent: outcomes.len() as u64,
            answered,
            revisions: labeled,
            truncated,
            first_error: outcomes.iter().find_map(|outcome| match outcome {
                Outcome::Unanswered(error) => Some(error.clone()),
                Outcome::Answered(_) => None,
            }),
        }
    }

    /// Whether every requested request got a response.
    pub fn is_complete(&self) -> bool {
        self.answered == self.requested
    }
}

fn with_evidence(mut entry: RevisionAnswers, mut failures: Vec<Evidence>) -> RevisionAnswers {
    failures.sort_by(|a, b| a.trace_id.cmp(&b.trace_id));
    failures.truncate(MAX_EVIDENCE);
    entry.evidence = failures;
    entry
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use super::*;

    fn answer(trace: u128, status: u16, revision: Option<&str>) -> Outcome {
        Outcome::Answered(Answer {
            trace_id: TraceId::from(trace),
            status: HttpStatus::try_from(status).unwrap(),
            revision: revision.map(|r| r.parse().unwrap()),
        })
    }

    #[test]
    fn a_probe_set_needs_nonempty_distinct_labeled_answers() {
        assert!(Probes::from_answers(0, &[]).is_none());
        let a = answer(1, 200, Some("blue"));
        assert!(Probes::from_answers(1, std::slice::from_ref(&a)).is_some());
        assert!(Probes::from_answers(2, &[a.clone(), a]).is_none());
        assert!(Probes::from_answers(1, &[answer(2, 200, None)]).is_none());
        assert!(Probes::from_answers(1, &[Outcome::Unanswered("lost".into())]).is_none());
    }

    fn evidence(trace: u128, status: u16) -> Evidence {
        Evidence {
            trace_id: TraceId::from(trace),
            http_status: HttpStatus::try_from(status).unwrap(),
        }
    }

    #[test]
    fn responses_are_tallied_per_revision_with_the_unlabeled_ones_last() {
        let outcomes = [
            answer(9, 200, Some("bbbbbbbbbb")),
            answer(1, 503, None),
            Outcome::Unanswered("io: connection refused".to_owned()),
            answer(8, 500, Some("bbbbbbbbbb")),
            answer(7, 200, Some("aaaaaaaaaa")),
            answer(6, 404, Some("bbbbbbbbbb")),
            answer(5, 502, Some("bbbbbbbbbb")),
            answer(4, 500, Some("bbbbbbbbbb")),
            answer(3, 500, Some("bbbbbbbbbb")),
            Outcome::Unanswered("timeout: global".to_owned()),
        ];

        let tally = SendTally::of(12, &outcomes);

        assert_eq!(
            tally,
            SendTally {
                requested: 12,
                sent: 10,
                answered: 8,
                revisions: vec![
                    RevisionAnswers {
                        revision: Some("aaaaaaaaaa".parse().unwrap()),
                        answered: 1,
                        statuses: BTreeMap::from([(200, 1)]),
                        evidence: vec![],
                    },
                    RevisionAnswers {
                        revision: Some("bbbbbbbbbb".parse().unwrap()),
                        answered: 6,
                        statuses: BTreeMap::from([(200, 1), (404, 1), (500, 3), (502, 1)]),
                        evidence: vec![evidence(3, 500), evidence(4, 500), evidence(5, 502)],
                    },
                    RevisionAnswers {
                        revision: None,
                        answered: 1,
                        statuses: BTreeMap::from([(503, 1)]),
                        evidence: vec![evidence(1, 503)],
                    },
                ],
                truncated: false,
                first_error: Some("io: connection refused".to_owned()),
            }
        );
        assert!(!tally.is_complete());
    }

    #[test]
    fn a_run_where_every_request_was_answered_is_complete() {
        let tally = SendTally::of(2, &[answer(1, 500, None), answer(2, 200, None)]);
        assert!(tally.is_complete());
        assert_eq!(tally.first_error, None);
        assert_eq!(tally.sent, 2);
    }

    #[test]
    fn more_than_sixteen_revisions_keep_the_sixteen_with_the_most_responses() {
        let mut outcomes = Vec::new();
        for r in 0..18u128 {
            let revision = format!("rev-{r:02}");
            let responses = if r == 3 || r == 11 { 1 } else { 2 };
            for i in 0..responses {
                outcomes.push(answer(r * 10 + i, 200, Some(&revision)));
            }
        }
        outcomes.push(answer(999, 200, None));

        let tally = SendTally::of(outcomes.len() as u64, &outcomes);

        assert!(tally.truncated);
        assert_eq!(tally.answered, 35);
        let listed: Vec<Option<String>> = tally
            .revisions
            .iter()
            .map(|r| r.revision.as_ref().map(ToString::to_string))
            .collect();
        let mut want: Vec<Option<String>> = (0..18)
            .filter(|r| *r != 3 && *r != 11)
            .map(|r| Some(format!("rev-{r:02}")))
            .collect();
        want.push(None);
        assert_eq!(listed, want);
    }

    #[test]
    fn a_tie_at_the_bound_keeps_the_revisions_that_sort_first() {
        let outcomes: Vec<Outcome> = (0..17u128)
            .map(|r| answer(r, 200, Some(&format!("rev-{r:02}"))))
            .collect();

        let tally = SendTally::of(17, &outcomes);

        assert!(tally.truncated);
        assert_eq!(tally.revisions.len(), 16);
        assert_eq!(
            tally.revisions.last().unwrap().revision,
            Some("rev-15".parse().unwrap())
        );
    }

    #[test]
    fn exactly_sixteen_revisions_are_all_listed() {
        let outcomes: Vec<Outcome> = (0..16u128)
            .map(|r| answer(r, 200, Some(&format!("rev-{r:02}"))))
            .collect();

        let tally = SendTally::of(16, &outcomes);

        assert!(!tally.truncated);
        assert_eq!(tally.revisions.len(), 16);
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

    fn config() -> Config {
        Config {
            failure_persistence: None,
            ..Config::default()
        }
    }

    fn outcome(revisions: usize) -> impl Strategy<Value = Outcome> {
        prop_oneof![
            8 => (any::<u128>(), 100u16..600, proptest::option::of(0..revisions)).prop_map(
                |(trace, status, revision)| Outcome::Answered(Answer {
                    trace_id: TraceId::from(trace),
                    status: HttpStatus::try_from(status).unwrap(),
                    revision: revision.map(|r| format!("rev-{r}").parse().unwrap()),
                })
            ),
            1 => "[a-z ]{1,12}".prop_map(Outcome::Unanswered),
        ]
    }

    fn outcomes() -> impl Strategy<Value = Vec<Outcome>> {
        prop_oneof![
            proptest::collection::vec(outcome(3), 0..40),
            proptest::collection::vec(outcome(24), 0..120),
        ]
    }

    fn answers(outcomes: &[Outcome]) -> Vec<&Answer> {
        outcomes
            .iter()
            .filter_map(|o| match o {
                Outcome::Answered(answer) => Some(answer),
                Outcome::Unanswered(_) => None,
            })
            .collect()
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn every_sent_request_is_answered_or_not_and_counted_once(
            outcomes in outcomes(),
            extra in 0u64..3,
        ) {
            let requested = outcomes.len() as u64 + extra;
            let tally = SendTally::of(requested, &outcomes);
            let answers = answers(&outcomes);
            prop_assert_eq!(tally.requested, requested);
            prop_assert_eq!(tally.sent, outcomes.len() as u64);
            prop_assert_eq!(tally.answered, answers.len() as u64);
            prop_assert_eq!(tally.is_complete(), extra == 0 && answers.len() == outcomes.len());
            for entry in &tally.revisions {
                let mine: Vec<&&Answer> = answers.iter().filter(|a| a.revision == entry.revision).collect();
                prop_assert_eq!(entry.answered, mine.len() as u64);
                prop_assert!(entry.answered > 0);
                let mut statuses = BTreeMap::new();
                for answer in &mine {
                    *statuses.entry(answer.status.code()).or_insert(0) += 1;
                }
                prop_assert_eq!(&entry.statuses, &statuses);
                let mut failures: Vec<&TraceId> = mine.iter().filter(|a| a.status.is_5xx()).map(|a| &a.trace_id).collect();
                failures.sort();
                let shown: Vec<&TraceId> = entry.evidence.iter().map(|e| &e.trace_id).collect();
                prop_assert_eq!(shown, failures.into_iter().take(MAX_EVIDENCE).collect::<Vec<_>>());
                for item in &entry.evidence {
                    prop_assert!(mine.iter().any(|a| a.trace_id == item.trace_id && a.status == item.http_status));
                }
            }
            let listed: u64 = tally.revisions.iter().map(|r| r.answered).sum();
            prop_assert_eq!(listed == tally.answered, !tally.truncated);
        }

        #[test]
        fn revisions_are_in_order_with_the_unlabeled_responses_last_and_at_most_sixteen(
            outcomes in outcomes(),
        ) {
            let tally = SendTally::of(outcomes.len() as u64, &outcomes);
            let answers = answers(&outcomes);
            let distinct: std::collections::BTreeSet<&Revision> =
                answers.iter().filter_map(|a| a.revision.as_ref()).collect();
            let labeled: Vec<&Revision> = tally.revisions.iter().filter_map(|r| r.revision.as_ref()).collect();
            prop_assert!(labeled.windows(2).all(|w| w[0] < w[1]));
            prop_assert_eq!(labeled.len(), distinct.len().min(MAX_REVISIONS));
            prop_assert_eq!(tally.truncated, distinct.len() > MAX_REVISIONS);
            let unlabeled = answers.iter().any(|a| a.revision.is_none());
            let unlabeled_entries: Vec<usize> = tally.revisions.iter().enumerate()
                .filter(|(_, r)| r.revision.is_none()).map(|(i, _)| i).collect();
            let want: Vec<usize> = if unlabeled { vec![tally.revisions.len() - 1] } else { vec![] };
            prop_assert_eq!(unlabeled_entries, want);
            let least_kept = tally.revisions.iter().filter(|r| r.revision.is_some()).map(|r| r.answered).min();
            for revision in &distinct {
                if !labeled.contains(revision) {
                    let left_out = answers.iter().filter(|a| a.revision.as_ref() == Some(*revision)).count() as u64;
                    prop_assert!(least_kept.is_some_and(|least| least >= left_out));
                }
            }
        }

        #[test]
        fn the_first_error_is_the_error_of_the_first_unanswered_request(outcomes in outcomes()) {
            let tally = SendTally::of(outcomes.len() as u64, &outcomes);
            let first = outcomes.iter().find_map(|o| match o {
                Outcome::Unanswered(error) => Some(error.clone()),
                Outcome::Answered(_) => None,
            });
            prop_assert_eq!(tally.first_error, first);
        }

        #[test]
        fn the_tally_does_not_depend_on_the_order_of_the_answers(
            (outcomes, shuffled) in outcomes().prop_flat_map(|o| (Just(o.clone()), Just(o).prop_shuffle())),
        ) {
            let mut a = SendTally::of(outcomes.len() as u64, &outcomes);
            let mut b = SendTally::of(shuffled.len() as u64, &shuffled);
            a.first_error = None;
            b.first_error = None;
            prop_assert_eq!(a, b);
        }
    }
}
