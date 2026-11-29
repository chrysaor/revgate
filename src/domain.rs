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

impl SpanId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for SpanId {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        parse_hex_id("span_id", value, 16).map(Self)
    }
}

/// An allowed increase in 5xx rate, in percentage points, held exactly as
/// `mantissa / 10^fraction_digits`. It is written as digits, optionally followed by a point
/// and 1 to 9 digits, and the digits without the point must fit in a `u64`.
#[derive(Debug, Clone, Copy)]
pub struct MaxDeltaPp {
    mantissa: u64,
    fraction_digits: u32,
    nearest_f64: f64,
}

impl MaxDeltaPp {
    const MAX_FRACTION_DIGITS: usize = 9;

    pub fn mantissa(self) -> u64 {
        self.mantissa
    }

    pub fn fraction_digits(self) -> u32 {
        self.fraction_digits
    }

    /// The `f64` nearest to the allowance, for the report. The verdict does not use it.
    pub fn nearest_f64(self) -> f64 {
        self.nearest_f64
    }
}

impl FromStr for MaxDeltaPp {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = || {
            format!(
                "max delta must be digits with an optional point and 1 to {} more digits, \
                 such as 5 or 0.25, at most {} without the point, got {value:?}",
                Self::MAX_FRACTION_DIGITS,
                u64::MAX
            )
        };
        let is_digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        let (whole, fraction) = match value.split_once('.') {
            Some((whole, fraction))
                if is_digits(fraction) && fraction.len() <= Self::MAX_FRACTION_DIGITS =>
            {
                (whole, fraction)
            }
            Some(_) => return Err(invalid()),
            None => (value, ""),
        };
        if !is_digits(whole) {
            return Err(invalid());
        }
        Ok(Self {
            mantissa: format!("{whole}{fraction}")
                .parse()
                .map_err(|_| invalid())?,
            fraction_digits: fraction.len() as u32,
            nearest_f64: value.parse().map_err(|_| invalid())?,
        })
    }
}

/// An HTTP response status code, from 100 to 599.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpStatus(u16);

impl HttpStatus {
    pub fn code(self) -> u16 {
        self.0
    }
}

impl TryFrom<u16> for HttpStatus {
    type Error = String;

    fn try_from(code: u16) -> Result<Self, Self::Error> {
        if (100..=599).contains(&code) {
            Ok(Self(code))
        } else {
            Err(format!("an HTTP status must be 100 to 599, got {code}"))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSpan {
    pub trace_id: TraceId,
    pub span_id: SpanId,
    pub revision: Revision,
    pub http_status: HttpStatus,
}

impl ServerSpan {
    pub fn is_5xx(&self) -> bool {
        (500..=599).contains(&self.http_status.code())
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
pub(crate) mod allowances {
    use proptest::prelude::*;

    pub fn text((mantissa, fraction_digits): (u64, u32)) -> String {
        let fraction_digits = fraction_digits as usize;
        let digits = format!("{mantissa:0width$}", width = fraction_digits + 1);
        let (whole, fraction) = digits.split_at(digits.len() - fraction_digits);
        if fraction.is_empty() {
            whole.to_owned()
        } else {
            format!("{whole}.{fraction}")
        }
    }

    pub fn valid() -> impl Strategy<Value = (u64, u32)> {
        prop_oneof![
            (0u64..=10_000, Just(2u32)),
            (0u64..=100_000_000_000, 0u32..=9),
            (any::<u64>(), 0u32..=9),
        ]
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn a_max_delta_is_digits_with_an_optional_fraction_of_up_to_nine_digits() {
        for value in [
            "0",
            "5",
            "0.3",
            "007",
            "00.50",
            "0.000000001",
            "18446744073709551615",
            "184467440737.09551615",
        ] {
            assert!(value.parse::<MaxDeltaPp>().is_ok(), "{value:?}");
        }
    }

    #[test]
    fn a_max_delta_in_any_other_form_is_rejected() {
        for value in [
            "",
            "1e2",
            "1E2",
            "+5",
            ".5",
            "5.",
            ".",
            "-0",
            "-0.0",
            "-1",
            "NaN",
            "inf",
            "infinity",
            "0.1234567891",
            "18446744073709551616",
            "1844674407370955161.6",
            " 5",
            "5 ",
            "5..0",
            "1.2.3",
            "0x10",
            "1_000",
            "\u{0663}",
        ] {
            assert!(value.parse::<MaxDeltaPp>().is_err(), "{value:?}");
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

    fn is_plain_decimal(value: &str) -> bool {
        let parts: Vec<&str> = value.split('.').collect();
        let digits_only = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        let fits = |digits: &str| {
            let significant = digits.trim_start_matches('0');
            significant.len() < 20
                || (significant.len() == 20 && significant <= "18446744073709551615")
        };
        match parts.as_slice() {
            [whole] => digits_only(whole) && fits(whole),
            [whole, fraction] => {
                digits_only(whole)
                    && digits_only(fraction)
                    && fraction.len() <= 9
                    && fits(&format!("{whole}{fraction}"))
            }
            _ => false,
        }
    }

    fn max_delta_candidates() -> impl Strategy<Value = String> {
        prop_oneof![
            any::<String>(),
            any::<f64>().prop_map(|v| v.to_string()),
            "[-+]?[0-9]{0,4}(\\.[0-9]{0,11})?([eE][-+]?[0-9]{1,3})?",
            "[0-9.]{0,24}",
            "0{0,30}1[0-9]{19}",
            "1[0-9]{9}\\.[0-9]{9,10}",
            Just("NaN".to_owned()),
            Just("inf".to_owned()),
        ]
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
        fn a_max_delta_is_accepted_exactly_when_it_is_a_plain_decimal(value in max_delta_candidates()) {
            match value.parse::<MaxDeltaPp>() {
                Ok(max) => {
                    prop_assert!(is_plain_decimal(&value), "accepted {value:?}");
                    let digits = value.bytes().filter(u8::is_ascii_digit);
                    let mantissa = digits.fold(0u128, |n, b| n * 10 + u128::from(b - b'0'));
                    let fraction = value.split_once('.').map_or("", |(_, fraction)| fraction);
                    prop_assert_eq!(u128::from(max.mantissa()), mantissa);
                    prop_assert_eq!(max.fraction_digits() as usize, fraction.len());
                    prop_assert_eq!(max.nearest_f64(), value.parse::<f64>().unwrap());
                    prop_assert!(max.nearest_f64().is_finite());
                    prop_assert!(max.nearest_f64().is_sign_positive(), "accepted {value:?}");
                }
                Err(_) => prop_assert!(!is_plain_decimal(&value), "rejected {value:?}"),
            }
        }

        #[test]
        fn every_plain_decimal_max_delta_round_trips(allowance in allowances::valid()) {
            let text = allowances::text(allowance);
            let max = text.parse::<MaxDeltaPp>().unwrap();
            prop_assert_eq!((max.mantissa(), max.fraction_digits()), allowance);
            prop_assert_eq!(max.nearest_f64(), text.parse::<f64>().unwrap());
        }

        #[test]
        fn a_negative_max_delta_is_rejected(allowance in allowances::valid()) {
            let text = format!("-{}", allowances::text(allowance));
            prop_assert!(text.parse::<MaxDeltaPp>().is_err(), "{:?}", text);
        }

        #[test]
        fn an_http_status_is_accepted_exactly_from_100_to_599(code in prop_oneof![any::<u16>(), 90u16..610]) {
            let valid = (100..600).contains(&code);
            match HttpStatus::try_from(code) {
                Ok(status) => {
                    prop_assert!(valid, "accepted {code}");
                    prop_assert_eq!(status.code(), code);
                }
                Err(_) => prop_assert!(!valid, "rejected {code}"),
            }
        }

        #[test]
        fn a_span_is_5xx_exactly_for_status_500_to_599(code in 100u16..600) {
            let span = ServerSpan {
                trace_id: "a".repeat(32).parse().unwrap(),
                span_id: "b".repeat(16).parse().unwrap(),
                revision: "rev".parse().unwrap(),
                http_status: HttpStatus::try_from(code).unwrap(),
            };
            prop_assert_eq!(span.is_5xx(), (500..600).contains(&code));
        }

        #[test]
        fn an_observation_counts_the_spans_of_each_revision(
            spans in proptest::collection::vec((0u8..3, 100u16..600), 0..60),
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
                    http_status: HttpStatus::try_from(http_status).unwrap(),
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
