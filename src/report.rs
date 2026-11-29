//! Turns a verdict, a list of revisions, a diagnosis, the spans of a trace, or a query failure
//! into the stdout JSON object and the exit code.

use std::num::NonZeroU64;

use serde::Serialize;

use crate::diagnosis::{Check, Diagnosis};
use crate::domain::{MaxDeltaPp, RevisionSummary, RevisionTally};
use crate::trace::{SpanKind, SpanStatus, TraceView};
use crate::verdict::{Evidence, InconclusiveReason, Verdict};

pub const SCHEMA_VERSION: u32 = 1;
/// The exit code when revgate cannot encode or write its report.
pub const EXIT_INTERNAL: u8 = 5;
pub const COMPARE_SCHEMA: &str = include_str!("../schema/compare.v1.json");
pub const REVISIONS_SCHEMA: &str = include_str!("../schema/revisions.v1.json");
pub const DOCTOR_SCHEMA: &str = include_str!("../schema/doctor.v1.json");
pub const TRACE_SCHEMA: &str = include_str!("../schema/trace.v1.json");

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
}

impl Status {
    /// The statuses that `compare` reports.
    pub const COMPARE: [Status; 4] = [
        Status::Pass,
        Status::Regression,
        Status::Inconclusive,
        Status::QueryFailed,
    ];
    /// The statuses that `revisions` reports.
    pub const REVISIONS: [Status; 2] = [Status::Ok, Status::QueryFailed];
    /// The statuses that `doctor` reports.
    pub const DOCTOR: [Status; 3] = [Status::Ok, Status::ChecksFailed, Status::QueryFailed];
    /// The statuses that `trace` reports.
    pub const TRACE: [Status; 3] = [Status::Ok, Status::NotFound, Status::QueryFailed];

    pub fn exit_code(self) -> u8 {
        match self {
            Status::Ok => 0,
            Status::Pass => 0,
            Status::Regression => 1,
            Status::Inconclusive => 3,
            Status::QueryFailed => 4,
            Status::ChecksFailed => 1,
            Status::NotFound => 6,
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

#[derive(Debug, Serialize)]
pub struct CompareOutput {
    schema_version: u32,
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
    expected_per_revision: u64,
    baseline: TallyOutput,
    candidate: TallyOutput,
    #[serde(skip_serializing_if = "Option::is_none")]
    delta_pp: Option<f64>,
    max_delta_pp: f64,
    evidence: Vec<EvidenceOutput>,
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
#[serde(untagged)]
pub enum Output {
    Compare(CompareOutput),
    Revisions(RevisionsOutput),
    Doctor(DoctorOutput),
    Failure(FailureOutput),
    Trace(TraceOutput),
    NotFound(NotFoundOutput),
}

#[derive(Debug)]
pub struct Report {
    pub status: Status,
    pub output: Output,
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

pub fn verdict(
    verdict: &Verdict,
    baseline: &RevisionTally,
    candidate: &RevisionTally,
    evidence: &[Evidence],
    expected_per_revision: NonZeroU64,
    max_delta_pp: MaxDeltaPp,
) -> Report {
    let (status, reason, delta_pp) = match verdict {
        Verdict::Pass { delta_pp } => (Status::Pass, None, Some(*delta_pp)),
        Verdict::Regression { delta_pp } => (Status::Regression, None, Some(*delta_pp)),
        Verdict::Inconclusive {
            reason: InconclusiveReason::InsufficientSpans,
        } => (Status::Inconclusive, Some(Reason::InsufficientSpans), None),
    };
    Report {
        status,
        output: Output::Compare(CompareOutput {
            schema_version: SCHEMA_VERSION,
            status,
            reason,
            expected_per_revision: expected_per_revision.get(),
            baseline: tally_output(baseline),
            candidate: tally_output(candidate),
            delta_pp,
            max_delta_pp: max_delta_pp.nearest_f64(),
            evidence: evidence_output(evidence),
        }),
    }
}

pub fn revisions(summaries: &[RevisionSummary]) -> Report {
    let status = Status::Ok;
    Report {
        status,
        output: Output::Revisions(RevisionsOutput {
            schema_version: SCHEMA_VERSION,
            status,
            revisions: summaries
                .iter()
                .map(|s| RevisionOutput {
                    revision: s.tally.revision.to_string(),
                    observed: s.tally.observed,
                    http_5xx: s.tally.http_5xx,
                    first_seen: s.first_seen.to_string(),
                    last_seen: s.last_seen.to_string(),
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

pub fn doctor(diagnosis: &Diagnosis) -> Report {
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

/// The report of one trace: `ok` with its bounded spans, or `not_found` when IMBH holds no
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

pub fn query_failed(error: &str) -> Report {
    let status = Status::QueryFailed;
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
    use crate::domain::{HttpStatus, ServerSpan, StartTime, allowances};
    use crate::verdict::evidence;

    const STATUS_TABLE: [(&str, u8); 7] = [
        ("ok", 0),
        ("pass", 0),
        ("regression", 1),
        ("checks_failed", 1),
        ("inconclusive", 3),
        ("query_failed", 4),
        ("not_found", 6),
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
                first_seen: StartTime::from_unix_nanos(a.min(b)),
                last_seen: StartTime::from_unix_nanos(a.max(b)),
            }
        });
        proptest::collection::vec(summary, 0..6)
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
                http_5xx,
            },
        )
    }

    fn verdict() -> impl Strategy<Value = Verdict> {
        let delta = prop_oneof![
            any::<f64>().prop_filter("finite", |d| d.is_finite()),
            -100.0f64..=100.0
        ];
        prop_oneof![
            delta
                .clone()
                .prop_map(|delta_pp| Verdict::Pass { delta_pp }),
            delta.prop_map(|delta_pp| Verdict::Regression { delta_pp }),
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
                    })
                    .collect()
            },
        )
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn every_verdict_report_matches_the_schema_and_the_exit_code_table(
            verdict in verdict(),
            baseline in tally(),
            candidate in tally(),
            failures in failures(),
            expected in 1u64..,
            allowance in allowances::valid(),
        ) {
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
                Verdict::Pass { delta_pp } | Verdict::Regression { delta_pp } => {
                    prop_assert_eq!(&output["delta_pp"], &Value::from(delta_pp));
                }
                Verdict::Inconclusive { .. } => {
                    prop_assert_eq!(&output["reason"], "insufficient_spans");
                }
            }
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
        fn every_doctor_report_matches_its_schema_and_keeps_each_check_in_order(
            diagnosis in diagnosis(),
        ) {
            let report = doctor(&diagnosis);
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
                serde_json::json!({
                    "name": name,
                    "result": outcome(c.is_ok()),
                    "failing": c.failing,
                    "trace_ids": c.examples.iter().map(|t| t.as_str()).collect::<Vec<_>>(),
                })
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
    fn every_status_has_one_row_in_the_exit_code_table() {
        for status in Status::COMPARE
            .into_iter()
            .chain(Status::REVISIONS)
            .chain(Status::DOCTOR)
            .chain(Status::TRACE)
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
