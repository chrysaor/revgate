//! The checks of `doctor`: whether the SERVER spans of a Deployment record what `compare`
//! needs to count them.

use std::collections::BTreeSet;

use crate::domain::{HttpStatus, Revision, Route, SpanId, TraceId};

/// What `doctor` reads of one SERVER span. A value that the span lacks, or that does not
/// parse, is `None` or `false`. That is an observation about the app, not an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedSpan {
    pub trace_id: TraceId,
    pub span_id: SpanId,
    pub name: String,
    pub revision: Option<Revision>,
    pub has_run_id: bool,
    pub http_status: Option<HttpStatus>,
}

/// The distinct spans that one query read, and whether the query stopped at its row limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedSpans {
    pub spans: Vec<ObservedSpan>,
    pub truncated: bool,
}

/// A rule that every span must follow for `compare` to count it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// The resource attribute `k8s.pod.label.pod-template-hash` is a revision that
    /// `--baseline` and `--candidate` accept.
    RevisionHash,
    /// The span attribute `revgate.run_id` is a string.
    RunId,
    /// `http.response.status_code` is a whole number from 100 to 599.
    StatusCode,
    /// The span name is `{method} {route}`.
    SpanName,
}

impl Check {
    /// The checks in the order `doctor` reports them. `RunId` is one of them only when the
    /// caller names a run.
    pub fn all(with_run_id: bool) -> Vec<Check> {
        [
            Some(Check::RevisionHash),
            with_run_id.then_some(Check::RunId),
            Some(Check::StatusCode),
            Some(Check::SpanName),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    pub fn passes(self, span: &ObservedSpan) -> bool {
        match self {
            Check::RevisionHash => span.revision.is_some(),
            Check::RunId => span.has_run_id,
            Check::StatusCode => span.http_status.is_some(),
            Check::SpanName => is_method_and_route(&span.name),
        }
    }
}

/// The most trace IDs that a failed check names.
pub const MAX_EXAMPLES: usize = 3;

/// How many spans break one check, and the first distinct trace IDs among them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckResult {
    pub check: Check,
    pub failing: u64,
    pub examples: Vec<TraceId>,
}

impl CheckResult {
    pub fn is_ok(&self) -> bool {
        self.failing == 0
    }
}

/// The outcome of every check on the spans of one query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosis {
    pub spans: u64,
    pub truncated: bool,
    pub checks: Vec<CheckResult>,
}

impl Diagnosis {
    /// Runs `checks` on distinct spans. With no span there is nothing to check, so `checks`
    /// is empty.
    pub fn of(observed: &ObservedSpans, checks: &[Check]) -> Self {
        let spans = &observed.spans;
        let run = |&check: &Check| {
            let failing: Vec<&ObservedSpan> = spans.iter().filter(|s| !check.passes(s)).collect();
            let traces: BTreeSet<&TraceId> = failing.iter().map(|s| &s.trace_id).collect();
            CheckResult {
                check,
                failing: failing.len() as u64,
                examples: traces.into_iter().take(MAX_EXAMPLES).cloned().collect(),
            }
        };
        Self {
            spans: spans.len() as u64,
            truncated: observed.truncated,
            checks: if spans.is_empty() {
                Vec::new()
            } else {
                checks.iter().map(run).collect()
            },
        }
    }

    /// Whether spans were found and every check passed.
    pub fn is_ok(&self) -> bool {
        self.spans > 0 && self.checks.iter().all(CheckResult::is_ok)
    }
}

/// Whether a SERVER span name has the form `{method} {route}` of the HTTP span conventions:
/// a method in ASCII capital letters, one space, and a route that starts with `/`, in a name
/// that `--route` accepts.
pub fn is_method_and_route(name: &str) -> bool {
    name.parse::<Route>().is_ok()
        && name.split_once(' ').is_some_and(|(method, route)| {
            !method.is_empty()
                && method.bytes().all(|b| b.is_ascii_uppercase())
                && route.starts_with('/')
        })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn span(trace: u8, name: &str) -> ObservedSpan {
        ObservedSpan {
            trace_id: format!("{trace:032x}").parse().unwrap(),
            span_id: format!("{trace:016x}").parse().unwrap(),
            name: name.to_owned(),
            revision: Some("aaaaaaaaaa".parse().unwrap()),
            has_run_id: true,
            http_status: Some(HttpStatus::try_from(200).unwrap()),
        }
    }

    fn observed(spans: Vec<ObservedSpan>) -> ObservedSpans {
        ObservedSpans {
            spans,
            truncated: false,
        }
    }

    fn trace(n: u8) -> TraceId {
        format!("{n:032x}").parse().unwrap()
    }

    #[test]
    fn the_checks_follow_the_issue_order_and_run_id_only_when_a_run_is_named() {
        use Check::*;
        assert_eq!(
            Check::all(true),
            vec![RevisionHash, RunId, StatusCode, SpanName]
        );
        assert_eq!(Check::all(false), vec![RevisionHash, StatusCode, SpanName]);
    }

    #[test]
    fn a_span_with_everything_passes_every_check() {
        let span = span(1, "GET /checkout");
        for check in Check::all(true) {
            assert!(check.passes(&span), "{check:?}");
        }
    }

    #[test]
    fn each_missing_value_breaks_only_its_own_check() {
        let full = span(1, "GET /checkout");
        let cases = [
            (
                Check::RevisionHash,
                ObservedSpan {
                    revision: None,
                    ..full.clone()
                },
            ),
            (
                Check::RunId,
                ObservedSpan {
                    has_run_id: false,
                    ..full.clone()
                },
            ),
            (
                Check::StatusCode,
                ObservedSpan {
                    http_status: None,
                    ..full.clone()
                },
            ),
            (Check::SpanName, span(1, "GET")),
        ];
        for (broken, span) in cases {
            for check in Check::all(true) {
                assert_eq!(check.passes(&span), check != broken, "{broken:?} {check:?}");
            }
        }
    }

    #[test]
    fn a_span_name_is_a_capital_method_one_space_and_a_path() {
        for name in [
            "GET /checkout",
            "POST /",
            "HTTP /orders/{id}",
            "GET /a b",
            "DELETE /é",
        ] {
            assert!(is_method_and_route(name), "{name:?} was rejected");
        }
        for name in [
            "",
            "GET",
            "GET ",
            "/checkout",
            " /checkout",
            "get /checkout",
            "Get /checkout",
            "GET checkout",
            "GET  /checkout",
            "GET\t/checkout",
            "GET /check\nout",
            "G3T /checkout",
            "ÉTÉ /checkout",
        ] {
            assert!(!is_method_and_route(name), "{name:?} was accepted");
        }
        assert!(is_method_and_route(&format!("GET /{}", "a".repeat(507))));
        assert!(!is_method_and_route(&format!("GET /{}", "a".repeat(508))));
    }

    #[test]
    fn no_span_gives_no_check_and_is_not_ok() {
        let diagnosis = Diagnosis::of(&observed(Vec::new()), &Check::all(true));
        assert_eq!(
            diagnosis,
            Diagnosis {
                spans: 0,
                truncated: false,
                checks: Vec::new()
            }
        );
        assert!(!diagnosis.is_ok());
    }

    #[test]
    fn a_failed_check_names_the_first_three_distinct_traces() {
        let mut spans: Vec<ObservedSpan> = [9, 4, 7, 2, 5].map(|t| span(t, "GET")).to_vec();
        spans.push(ObservedSpan {
            span_id: "00000000000000ff".parse().unwrap(),
            ..span(2, "GET")
        });
        spans.push(span(1, "GET /checkout"));
        let diagnosis = Diagnosis::of(
            &ObservedSpans {
                spans,
                truncated: true,
            },
            &[Check::RevisionHash, Check::SpanName],
        );
        assert_eq!(
            diagnosis,
            Diagnosis {
                spans: 7,
                truncated: true,
                checks: vec![
                    CheckResult {
                        check: Check::RevisionHash,
                        failing: 0,
                        examples: Vec::new()
                    },
                    CheckResult {
                        check: Check::SpanName,
                        failing: 6,
                        examples: vec![trace(2), trace(4), trace(5)]
                    },
                ]
            }
        );
        assert!(!diagnosis.is_ok());
    }

    #[test]
    fn spans_that_pass_every_check_are_ok() {
        let diagnosis = Diagnosis::of(
            &observed(vec![span(1, "GET /checkout"), span(2, "GET /health")]),
            &Check::all(true),
        );
        assert_eq!(diagnosis.spans, 2);
        assert_eq!(diagnosis.checks.len(), 4);
        assert!(diagnosis.checks.iter().all(CheckResult::is_ok));
        assert!(diagnosis.is_ok());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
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

    fn name() -> impl Strategy<Value = String> {
        prop_oneof![
            "[A-Z]{1,8} /[a-z/{}]{0,12}",
            "[A-Za-z]{0,8}[ \t]{0,2}[/a-z]{0,12}",
            any::<String>(),
        ]
    }

    fn observed_span() -> impl Strategy<Value = ObservedSpan> {
        (
            0u8..12,
            0u8..3,
            name(),
            proptest::option::of("[a-z0-9]{1,10}"),
            any::<bool>(),
            proptest::option::of(100u16..600),
        )
            .prop_map(
                |(trace, span, name, revision, has_run_id, status)| ObservedSpan {
                    trace_id: format!("{trace:032x}").parse().unwrap(),
                    span_id: format!("{span:016x}").parse().unwrap(),
                    name,
                    revision: revision.map(|r| r.parse().unwrap()),
                    has_run_id,
                    http_status: status.map(|s| HttpStatus::try_from(s).unwrap()),
                },
            )
    }

    fn distinct_spans() -> impl Strategy<Value = Vec<ObservedSpan>> {
        proptest::collection::vec(observed_span(), 0..30).prop_map(|spans| {
            let mut seen = BTreeSet::new();
            spans
                .into_iter()
                .filter(|s| seen.insert((s.trace_id.clone(), s.span_id.clone())))
                .collect()
        })
    }

    fn checks() -> impl Strategy<Value = Vec<Check>> {
        any::<bool>().prop_map(Check::all)
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn each_check_counts_the_spans_that_break_it_and_names_their_first_traces(
            spans in distinct_spans(),
            checks in checks(),
            truncated in any::<bool>(),
        ) {
            let diagnosis = Diagnosis::of(&ObservedSpans { spans: spans.clone(), truncated }, &checks);
            prop_assert_eq!(diagnosis.spans, spans.len() as u64);
            prop_assert_eq!(diagnosis.truncated, truncated);
            if spans.is_empty() {
                prop_assert!(diagnosis.checks.is_empty());
                prop_assert!(!diagnosis.is_ok());
                return Ok(());
            }
            let ran: Vec<Check> = diagnosis.checks.iter().map(|c| c.check).collect();
            prop_assert_eq!(&ran, &checks);
            for result in &diagnosis.checks {
                let failing: Vec<&ObservedSpan> = spans.iter().filter(|s| !result.check.passes(s)).collect();
                prop_assert_eq!(result.failing, failing.len() as u64);
                let traces: BTreeSet<TraceId> = failing.iter().map(|s| s.trace_id.clone()).collect();
                let want: Vec<TraceId> = traces.into_iter().take(MAX_EXAMPLES).collect();
                prop_assert_eq!(&result.examples, &want);
                prop_assert_eq!(result.is_ok(), failing.is_empty());
            }
            prop_assert_eq!(diagnosis.is_ok(), diagnosis.checks.iter().all(CheckResult::is_ok));
        }

        #[test]
        fn the_diagnosis_does_not_depend_on_the_order_of_the_spans(
            (spans, shuffled) in distinct_spans().prop_flat_map(|s| (Just(s.clone()), Just(s).prop_shuffle())),
            checks in checks(),
        ) {
            prop_assert_eq!(
                Diagnosis::of(&ObservedSpans { spans, truncated: false }, &checks),
                Diagnosis::of(&ObservedSpans { spans: shuffled, truncated: false }, &checks)
            );
        }

        #[test]
        fn a_name_passes_exactly_when_its_method_its_separator_and_its_route_are_valid(
            (method, method_ok) in prop_oneof![
                "[A-Z]{1,8}".prop_map(|method| (method, true)),
                prop_oneof![Just(String::new()), "[A-Z]{0,3}[a-z0-9.]{1,3}[A-Z]{0,3}"]
                    .prop_map(|method| (method, false)),
            ],
            (separator, separator_ok) in prop_oneof![
                3 => Just((" ", true)),
                1 => Just(("", false)),
                1 => Just(("  ", false)),
                1 => Just(("\t", false)),
            ],
            (route, route_ok) in prop_oneof![
                "/[a-z0-9/{}:.-]{0,12}".prop_map(|route| (route, true)),
                prop_oneof![
                    Just(String::new()),
                    "[a-z]{1,4}[a-z/]{0,6}",
                    "/[a-z]{0,4}[\\x00-\\x1f\\x7f]",
                    "/a{512,520}",
                ]
                .prop_map(|route| (route, false)),
            ],
        ) {
            let name = format!("{method}{separator}{route}");
            prop_assert_eq!(
                is_method_and_route(&name),
                method_ok && separator_ok && route_ok,
                "{:?}",
                name
            );
        }

        #[test]
        fn every_check_reads_only_its_own_value(span in observed_span()) {
            prop_assert_eq!(Check::RevisionHash.passes(&span), span.revision.is_some());
            prop_assert_eq!(Check::RunId.passes(&span), span.has_run_id);
            prop_assert_eq!(Check::StatusCode.passes(&span), span.http_status.is_some());
            prop_assert_eq!(Check::SpanName.passes(&span), is_method_and_route(&span.name));
        }
    }
}
