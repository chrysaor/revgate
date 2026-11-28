//! Turns a verdict or a query failure into the stdout JSON object and the exit code.

use std::num::NonZeroU64;

use serde::Serialize;

use crate::domain::{MaxDeltaPp, RevisionTally};
use crate::imbh::QueryError;
use crate::verdict::{Evidence, InconclusiveReason, Verdict};

pub const SCHEMA_VERSION: u32 = 1;
pub const COMPARE_SCHEMA: &str = include_str!("../schema/compare.v1.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pass,
    Regression,
    Inconclusive,
    QueryFailed,
}

impl Status {
    pub const ALL: [Status; 4] = [
        Status::Pass,
        Status::Regression,
        Status::Inconclusive,
        Status::QueryFailed,
    ];

    pub fn exit_code(self) -> u8 {
        match self {
            Status::Pass => 0,
            Status::Regression => 1,
            Status::Inconclusive => 3,
            Status::QueryFailed => 4,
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
pub struct FailureOutput {
    schema_version: u32,
    status: Status,
    error: String,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Output {
    Compare(CompareOutput),
    Failure(FailureOutput),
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
            http_status: e.http_status,
        })
        .collect()
}

pub fn verdict(
    verdict: &Verdict,
    baseline: &RevisionTally,
    candidate: &RevisionTally,
    expected_per_revision: NonZeroU64,
    max_delta_pp: MaxDeltaPp,
) -> Report {
    let (status, reason, delta_pp, evidence) = match verdict {
        Verdict::Pass { delta_pp } => (Status::Pass, None, Some(*delta_pp), vec![]),
        Verdict::Regression { delta_pp, evidence } => (
            Status::Regression,
            None,
            Some(*delta_pp),
            evidence_output(evidence),
        ),
        Verdict::Inconclusive {
            reason: InconclusiveReason::InsufficientSpans,
        } => (
            Status::Inconclusive,
            Some(Reason::InsufficientSpans),
            None,
            vec![],
        ),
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
            max_delta_pp: max_delta_pp.get(),
            evidence,
        }),
    }
}

pub fn query_failed(error: &QueryError) -> Report {
    let status = Status::QueryFailed;
    Report {
        status,
        output: Output::Failure(FailureOutput {
            schema_version: SCHEMA_VERSION,
            status,
            error: error.to_string(),
        }),
    }
}
