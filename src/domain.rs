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

    fn is_token_char(c: char) -> bool {
        c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
    }

    fn candidates() -> impl Strategy<Value = String> {
        prop_oneof![
            any::<String>(),
            "[A-Za-z0-9._-]{0,260}",
            "[A-Za-z0-9._' ;=\\\\-]{0,70}",
            "[0-9a-fA-FgG]{0,40}",
        ]
    }

    fn token_rule<T>(value: &str, max_len: usize) -> Result<(), TestCaseError>
    where
        T: FromStr<Err = String> + fmt::Display,
    {
        let valid = (1..=max_len).contains(&value.len()) && value.chars().all(is_token_char);
        match value.parse::<T>() {
            Ok(token) => {
                prop_assert!(valid, "accepted {value:?}");
                prop_assert_eq!(token.to_string(), value);
            }
            Err(message) => prop_assert!(!valid, "rejected {value:?}: {message}"),
        }
        Ok(())
    }

    fn sql_safe(value: &str) -> bool {
        !value.contains('\'') && !value.contains('\\')
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn a_token_is_accepted_exactly_when_it_has_allowed_characters_and_length(value in candidates()) {
            token_rule::<Revision>(&value, 63)?;
            token_rule::<Namespace>(&value, 63)?;
            token_rule::<DeploymentName>(&value, 253)?;
            token_rule::<RunId>(&value, 128)?;
        }

        #[test]
        fn an_accepted_token_is_safe_inside_a_sql_literal(value in candidates()) {
            if let Ok(revision) = value.parse::<Revision>() {
                prop_assert!(sql_safe(revision.as_str()));
            }
            if let Ok(run_id) = value.parse::<RunId>() {
                prop_assert!(sql_safe(run_id.as_str()));
            }
        }

        #[test]
        fn a_route_is_accepted_exactly_when_it_is_short_and_has_no_control_character(
            value in prop_oneof![any::<String>(), "[ -~]{500,520}", "\\PC{0,40}[\\x00-\\x1f\\x7f]\\PC{0,4}"],
        ) {
            let valid = (1..=512).contains(&value.len()) && !value.chars().any(char::is_control);
            match value.parse::<Route>() {
                Ok(route) => {
                    prop_assert!(valid, "accepted {value:?}");
                    prop_assert_eq!(route.as_str(), value.as_str());
                }
                Err(_) => prop_assert!(!valid, "rejected {value:?}"),
            }
        }

        #[test]
        fn a_trace_id_is_32_hex_digits_stored_in_lowercase(value in candidates()) {
            let valid = value.len() == 32 && value.chars().all(|c| c.is_ascii_hexdigit());
            match value.parse::<TraceId>() {
                Ok(id) => {
                    prop_assert!(valid, "accepted {value:?}");
                    prop_assert_eq!(id.as_str(), value.to_ascii_lowercase());
                    prop_assert_eq!(id.as_str().parse::<TraceId>(), Ok(id.clone()));
                }
                Err(_) => prop_assert!(!valid, "rejected {value:?}"),
            }
        }

        #[test]
        fn a_trace_id_in_any_case_is_the_same_id(value in "[0-9a-fA-F]{32}") {
            prop_assert_eq!(
                value.parse::<TraceId>(),
                value.to_ascii_lowercase().parse::<TraceId>()
            );
            prop_assert_eq!(
                value.parse::<TraceId>(),
                value.to_ascii_uppercase().parse::<TraceId>()
            );
        }

        #[test]
        fn a_span_id_is_16_hex_digits_and_its_case_does_not_matter(
            value in prop_oneof![candidates(), "[0-9a-fA-F]{16}"],
        ) {
            let valid = value.len() == 16 && value.chars().all(|c| c.is_ascii_hexdigit());
            let parsed = value.parse::<SpanId>();
            prop_assert_eq!(parsed.is_ok(), valid, "{:?}", value);
            if let Ok(id) = parsed {
                prop_assert_eq!(&id, &SpanId(value.to_ascii_lowercase()));
                prop_assert_eq!(value.to_ascii_uppercase().parse::<SpanId>(), Ok(id));
            }
        }

        #[test]
        fn a_max_delta_is_finite_and_not_negative(value in prop_oneof![
            any::<String>(),
            any::<f64>().prop_map(|v| v.to_string()),
            "-?[0-9]{0,3}(\\.[0-9]{0,3})?(e-?[0-9]{1,3})?",
            Just("NaN".to_owned()),
            Just("inf".to_owned()),
        ]) {
            if let Ok(max) = value.parse::<MaxDeltaPp>() {
                prop_assert!(max.get().is_finite() && max.get() >= 0.0, "accepted {value:?}");
            }
        }

        #[test]
        fn every_finite_non_negative_max_delta_round_trips(value in 0.0f64..=f64::MAX) {
            prop_assert_eq!(value.to_string().parse::<MaxDeltaPp>().map(MaxDeltaPp::get), Ok(value));
        }

        #[test]
        fn a_negative_max_delta_is_rejected(value in f64::MIN..-0.0f64) {
            prop_assume!(value < 0.0);
            prop_assert!(value.to_string().parse::<MaxDeltaPp>().is_err());
        }

        #[test]
        fn a_span_is_5xx_exactly_for_status_500_to_599(http_status in any::<u16>()) {
            let span = ServerSpan {
                trace_id: "a".repeat(32).parse().unwrap(),
                span_id: "b".repeat(16).parse().unwrap(),
                revision: "rev".parse().unwrap(),
                http_status,
            };
            prop_assert_eq!(span.is_5xx(), (500..600).contains(&http_status));
        }

        #[test]
        fn an_observation_counts_the_spans_of_each_revision(
            spans in proptest::collection::vec((0u8..3, 0u16..700), 0..60),
            expected in 1u64..40,
        ) {
            let revisions = ["base", "cand", "other"].map(|r| r.parse::<Revision>().unwrap());
            let spans: Vec<ServerSpan> = spans
                .iter()
                .enumerate()
                .map(|(i, &(revision, http_status))| ServerSpan {
                    trace_id: format!("{i:032x}").parse().unwrap(),
                    span_id: format!("{i:016x}").parse().unwrap(),
                    revision: revisions[usize::from(revision)].clone(),
                    http_status,
                })
                .collect();
            let [baseline, candidate, _] = &revisions;
            let observation = Observation::from_spans(baseline, candidate, &spans);
            for (tally, revision) in [(&observation.baseline, baseline), (&observation.candidate, candidate)] {
                let mine: Vec<&ServerSpan> = spans.iter().filter(|s| &s.revision == revision).collect();
                prop_assert_eq!(&tally.revision, revision);
                prop_assert_eq!(tally.observed, mine.len() as u64);
                prop_assert_eq!(tally.http_5xx, mine.iter().filter(|s| s.is_5xx()).count() as u64);
            }
            let failures: Vec<ServerSpan> = spans
                .iter()
                .filter(|s| &s.revision == candidate && s.is_5xx())
                .cloned()
                .collect();
            prop_assert_eq!(&observation.candidate_failures, &failures);
            let expected = NonZeroU64::new(expected).unwrap();
            prop_assert_eq!(
                observation.is_sufficient(expected),
                observation.baseline.observed >= expected.get()
                    && observation.candidate.observed >= expected.get()
            );
        }
    }
}
