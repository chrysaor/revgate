use std::fmt;
use std::num::NonZeroU64;
use std::str::FromStr;

fn parse_token(kind: &str, value: &str, max_len: usize) -> Result<String, String> {
    if value.is_empty() || value.len() > max_len {
        return Err(format!("{kind} must be 1 to {max_len} characters long"));
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(format!("{kind} may only contain [A-Za-z0-9._-]"));
    }
    Ok(value.to_owned())
}

macro_rules! token_type {
    ($(#[$meta:meta])* $name:ident, $kind:literal, $max_len:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = String;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                parse_token($kind, value, $max_len).map(Self)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

token_type!(
    /// A Deployment revision, identified by its `pod-template-hash` label.
    Revision,
    "revision",
    63
);
token_type!(Namespace, "namespace", 63);
token_type!(DeploymentName, "deployment", 253);
token_type!(RunId, "run id", 128);

/// An HTTP route as it appears in a SERVER span name, such as `GET /checkout`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route(String);

impl Route {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Route {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.is_empty() || value.len() > 512 {
            return Err("route must be 1 to 512 bytes long".to_owned());
        }
        if value.chars().any(char::is_control) {
            return Err("route must not contain control characters".to_owned());
        }
        Ok(Self(value.to_owned()))
    }
}

fn parse_hex_id(kind: &str, value: &str, len: usize) -> Result<String, String> {
    if value.len() == len && value.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(value.to_ascii_lowercase())
    } else {
        Err(format!(
            "{kind} must be {len} hex characters, got {value:?}"
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TraceId(String);

impl TraceId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for TraceId {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        parse_hex_id("trace_id", value, 32).map(Self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SpanId(String);

impl FromStr for SpanId {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        parse_hex_id("span_id", value, 16).map(Self)
    }
}

/// An allowed increase in 5xx rate, in percentage points. Finite and non-negative.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct MaxDeltaPp(f64);

impl MaxDeltaPp {
    pub fn get(self) -> f64 {
        self.0
    }
}

impl FromStr for MaxDeltaPp {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.parse::<f64>() {
            Ok(v) if v.is_finite() && v >= 0.0 => Ok(Self(v)),
            _ => Err("max delta must be a finite, non-negative number".to_owned()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSpan {
    pub trace_id: TraceId,
    pub span_id: SpanId,
    pub revision: Revision,
    pub http_status: u16,
}

impl ServerSpan {
    pub fn is_5xx(&self) -> bool {
        (500..=599).contains(&self.http_status)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionTally {
    pub revision: Revision,
    pub observed: u64,
    pub http_5xx: u64,
}

impl RevisionTally {
    pub fn count(revision: &Revision, spans: &[ServerSpan]) -> Self {
        let mine = spans.iter().filter(|s| &s.revision == revision);
        let (observed, http_5xx) =
            mine.fold((0, 0), |(n, f), s| (n + 1, f + u64::from(s.is_5xx())));
        Self {
            revision: revision.clone(),
            observed,
            http_5xx,
        }
    }

    pub fn is_sufficient(&self, expected: NonZeroU64) -> bool {
        self.observed >= expected.get()
    }
}

/// The deduplicated SERVER spans of one run, tallied per revision.
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    pub baseline: RevisionTally,
    pub candidate: RevisionTally,
    pub candidate_failures: Vec<ServerSpan>,
}

impl Observation {
    pub fn from_spans(baseline: &Revision, candidate: &Revision, spans: &[ServerSpan]) -> Self {
        Self {
            baseline: RevisionTally::count(baseline, spans),
            candidate: RevisionTally::count(candidate, spans),
            candidate_failures: spans
                .iter()
                .filter(|s| &s.revision == candidate && s.is_5xx())
                .cloned()
                .collect(),
        }
    }

    pub fn is_sufficient(&self, expected: NonZeroU64) -> bool {
        self.baseline.is_sufficient(expected) && self.candidate.is_sufficient(expected)
    }
}
