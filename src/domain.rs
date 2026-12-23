use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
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

/// The name of a ClickHouse database or table: 1 to 255 ASCII letters, digits, and
/// underscores. ClickHouse receives it as an `Identifier` query parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identifier(String);

impl Identifier {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Identifier {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.is_empty() || value.len() > 255 {
            return Err("a ClickHouse name must be 1 to 255 characters long".to_owned());
        }
        if !value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err("a ClickHouse name may only contain [A-Za-z0-9_]".to_owned());
        }
        Ok(Self(value.to_owned()))
    }
}

/// The key of a span or resource attribute: 1 to 255 ASCII letters, digits, `.`, `_`, `-`,
/// and `/`, such as `http.response.status_code` or a label key with a prefix,
/// `k8s.pod.label.app.kubernetes.io/version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeName(String);

impl AttributeName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for AttributeName {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.is_empty() || value.len() > 255 {
            return Err("an attribute name must be 1 to 255 characters long".to_owned());
        }
        if !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
        {
            return Err("an attribute name may only contain [A-Za-z0-9._/-]".to_owned());
        }
        Ok(Self(value.to_owned()))
    }
}

impl fmt::Display for AttributeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The attributes of a SERVER span that hold what revgate reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeNames {
    /// The resource attribute that holds the revision.
    pub revision: AttributeName,
    /// The span attribute that holds the run ID.
    pub run_id: AttributeName,
    /// The span attribute that holds the HTTP status code.
    pub status: AttributeName,
}

/// The resource attribute of the revision unless `--revision-attribute` names another.
pub const REVISION_ATTRIBUTE: &str = "k8s.pod.label.pod-template-hash";
/// The span attribute of the run ID unless `--run-id-attribute` names another.
pub const RUN_ID_ATTRIBUTE: &str = "revgate.run_id";
/// The span attribute of the HTTP status unless `--status-attribute` names another.
pub const STATUS_ATTRIBUTE: &str = "http.response.status_code";

impl Default for AttributeNames {
    fn default() -> Self {
        let name = |value: &str| AttributeName(value.to_owned());
        Self {
            revision: name(REVISION_ATTRIBUTE),
            run_id: name(RUN_ID_ATTRIBUTE),
            status: name(STATUS_ATTRIBUTE),
        }
    }
}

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

/// The routes of one `compare`: 1 to `Routes::MAX` distinct routes in the order given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routes(Vec<Route>);

impl Routes {
    /// The most routes of one `compare`. ClickHouse takes a query parameter of at most
    /// 128 KiB after URL encoding, and 32 routes of 512 bytes that each need escaping fit.
    pub const MAX: usize = 32;

    /// Takes the routes in the order given. No route, more than `MAX`, or a route given
    /// twice is an error.
    pub fn new(routes: Vec<Route>) -> Result<Self, String> {
        if routes.is_empty() {
            return Err("give at least one --route".to_owned());
        }
        if routes.len() > Self::MAX {
            return Err(format!(
                "at most {} --route values, got {}",
                Self::MAX,
                routes.len()
            ));
        }
        for (index, route) in routes.iter().enumerate() {
            if routes.iter().take(index).any(|earlier| earlier == route) {
                return Err(format!("--route '{}' is given twice", route.as_str()));
            }
        }
        Ok(Self(routes))
    }

    pub fn as_slice(&self) -> &[Route] {
        &self.0
    }

    /// The route whose name is `name`.
    pub fn find(&self, name: &str) -> Option<&Route> {
        self.0.iter().find(|route| route.as_str() == name)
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

/// The trace ID whose 32 hexadecimal digits are the number.
impl From<u128> for TraceId {
    fn from(value: u128) -> Self {
        Self(format!("{value:032x}"))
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

/// The unit of an allowance, and the name of the allowance in an error.
pub trait AllowanceUnit {
    const NAME: &'static str;
}

/// Percentage points of the 5xx rate, the unit of `--max-delta-pp`.
#[derive(Debug, Clone, Copy)]
pub enum Points {}

impl AllowanceUnit for Points {
    const NAME: &'static str = "max delta";
}

/// Percent of the baseline p95 latency, the unit of `--max-p95-increase-pct`.
#[derive(Debug, Clone, Copy)]
pub enum Percent {}

impl AllowanceUnit for Percent {
    const NAME: &'static str = "max p95 increase";
}

/// An allowed increase held exactly as `mantissa / 10^fraction_digits` of its unit. It is
/// written as digits, optionally followed by a point and 1 to 9 digits, and the digits without
/// the point must fit in a `u64`.
#[derive(Debug, Clone, Copy)]
pub struct Allowance<U> {
    mantissa: u64,
    fraction_digits: u32,
    nearest_f64: f64,
    unit: PhantomData<U>,
}

/// An allowed increase in 5xx rate, in percentage points.
pub type MaxDeltaPp = Allowance<Points>;

/// An allowed increase of the p95 latency, in percent of the baseline p95.
pub type MaxP95IncreasePct = Allowance<Percent>;

impl<U> Allowance<U> {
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

impl<U: AllowanceUnit> FromStr for Allowance<U> {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = || {
            format!(
                "{} must be digits with an optional point and 1 to {} more digits, \
                 such as 5 or 0.25, at most {} without the point, got {value:?}",
                U::NAME,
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
            unit: PhantomData,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Percentage(MaxDeltaPp);

impl FromStr for Percentage {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let invalid = || "expected a decimal percentage from 0 to 100".to_owned();
        let value = s.parse::<MaxDeltaPp>().map_err(|_| invalid())?;
        if value.mantissa() > 100 * 10u64.pow(value.fraction_digits()) {
            return Err(invalid());
        }
        Ok(Self(value))
    }
}

impl Percentage {
    pub fn compare(self, part: u64, total: u64) -> std::cmp::Ordering {
        (u128::from(part) * 10u128.pow(2 + self.0.fraction_digits()))
            .cmp(&(u128::from(total) * u128::from(self.0.mantissa())))
    }
    pub fn value(self) -> f64 {
        self.0.nearest_f64()
    }
}

/// An HTTP response status code, from 100 to 599.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpStatus(u16);

impl HttpStatus {
    pub fn code(self) -> u16 {
        self.0
    }

    /// Whether the status is a server error, 500 to 599.
    pub fn is_5xx(self) -> bool {
        (500..=599).contains(&self.0)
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

/// A SERVER span: its IDs, revision, and status, and its duration in nanoseconds when the
/// query read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSpan {
    pub trace_id: TraceId,
    pub span_id: SpanId,
    pub revision: Revision,
    pub http_status: HttpStatus,
    pub duration_ns: Option<u64>,
}

impl ServerSpan {
    pub fn is_5xx(&self) -> bool {
        self.http_status.is_5xx()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionTally {
    pub revision: Revision,
    pub observed: u64,
    pub http_5xx: u64,
}

/// Cumulative non-5xx request counts by upper bound in milliseconds, including +Inf.
pub type Histogram = BTreeMap<u64, u64>;
pub type HistogramPair = Result<(Histogram, Histogram), &'static str>;

#[derive(Clone, Debug)]
pub struct DeadlineSample {
    pub milliseconds: NonZeroU64,
    pub minimum: Percentage,
    pub baseline: Result<u64, &'static str>,
    pub candidate: Result<u64, &'static str>,
}

#[derive(Clone, Debug)]
pub struct Coverage {
    pub deadline: Option<DeadlineSample>,
    pub reason: &'static str,
    pub baseline_pods: usize,
    pub candidate_pods: usize,
}

impl RevisionTally {
    pub(crate) fn populations(&self, candidate: &Self) -> Option<(u64, u64)> {
        if self.revision == candidate.revision {
            return None;
        }
        Some((
            self.observed.checked_sub(self.http_5xx)?,
            candidate.observed.checked_sub(candidate.http_5xx)?,
        ))
    }

    pub fn merge_replicas(&mut self, counts: &[(u64, u64)]) -> Option<()> {
        let (observed, http_5xx) =
            counts
                .iter()
                .try_fold((0u64, 0u64), |(n, f), &(other, errors)| {
                    Some((
                        n.checked_add(other)?.checked_add(errors)?,
                        f.checked_add(errors)?,
                    ))
                })?;
        self.observed = observed;
        self.http_5xx = http_5xx;
        Some(())
    }

    pub fn count(revision: &Revision, spans: &[ServerSpan]) -> Self {
        Self::count_refs(revision, spans.iter())
    }

    fn count_refs<'a>(revision: &Revision, spans: impl Iterator<Item = &'a ServerSpan>) -> Self {
        let mine = spans.filter(|s| &s.revision == revision);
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

/// The durations in nanoseconds of the spans of one revision that did not answer with a
/// 5xx, in ascending order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Durations(Vec<u64>);

impl From<Vec<u64>> for Durations {
    fn from(mut durations: Vec<u64>) -> Self {
        durations.sort_unstable();
        Self(durations)
    }
}

impl Durations {
    /// The durations of the spans of `revision` without a 5xx that carry a duration.
    pub fn of(revision: &Revision, spans: &[ServerSpan]) -> Self {
        Self::of_refs(revision, spans.iter())
    }

    fn of_refs<'a>(revision: &Revision, spans: impl Iterator<Item = &'a ServerSpan>) -> Self {
        Self::from(
            spans
                .filter(|s| &s.revision == revision && !s.is_5xx())
                .filter_map(|s| s.duration_ns)
                .collect::<Vec<u64>>(),
        )
    }

    pub fn as_slice(&self) -> &[u64] {
        &self.0
    }
}

/// The deduplicated SERVER spans of one run, tallied per revision.
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    pub baseline: RevisionTally,
    pub candidate: RevisionTally,
    pub candidate_failures: Vec<ServerSpan>,
    pub baseline_durations: Durations,
    pub candidate_durations: Durations,
}

impl Observation {
    pub fn from_spans(baseline: &Revision, candidate: &Revision, spans: &[ServerSpan]) -> Self {
        Self::from_refs(baseline, candidate, spans.iter())
    }

    fn from_refs<'a>(
        baseline: &Revision,
        candidate: &Revision,
        spans: impl Iterator<Item = &'a ServerSpan> + Clone,
    ) -> Self {
        Self {
            baseline: RevisionTally::count_refs(baseline, spans.clone()),
            candidate: RevisionTally::count_refs(candidate, spans.clone()),
            candidate_failures: spans
                .clone()
                .filter(|s| &s.revision == candidate && s.is_5xx())
                .cloned()
                .collect(),
            baseline_durations: Durations::of_refs(baseline, spans.clone()),
            candidate_durations: Durations::of_refs(candidate, spans),
        }
    }

    pub fn is_sufficient(&self, expected: NonZeroU64) -> bool {
        self.baseline.is_sufficient(expected) && self.candidate.is_sufficient(expected)
    }
}

/// A SERVER span of `compare` and the route that its name matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutedSpan {
    pub route: Route,
    pub span: ServerSpan,
}

/// The observation of one route.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteObservation {
    pub route: Route,
    pub observation: Observation,
}

impl RouteObservation {
    /// The observation of each route from the spans of all of them, in the order of the
    /// routes.
    pub fn of_routes(
        routes: &Routes,
        baseline: &Revision,
        candidate: &Revision,
        spans: &[RoutedSpan],
    ) -> Vec<Self> {
        let mut groups: BTreeMap<_, Vec<&ServerSpan>> = routes
            .as_slice()
            .iter()
            .map(|route| (route.as_str(), Vec::new()))
            .collect();
        for row in spans {
            if let Some(group) = groups.get_mut(row.route.as_str()) {
                group.push(&row.span);
            }
        }
        routes
            .as_slice()
            .iter()
            .map(|route| {
                let group = groups.remove(route.as_str()).unwrap_or_default();
                Self {
                    route: route.clone(),
                    observation: Observation::from_refs(baseline, candidate, group.iter().copied()),
                }
            })
            .collect()
    }
}

/// The requests of one route, revision, and status that HTTP request metrics counted in the
/// window of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CountedRequests {
    pub route: Route,
    pub revision: Revision,
    pub http_status: HttpStatus,
    pub requests: u64,
    /// Whether every series of the count has a point at or after the end of the window, so
    /// that the count holds every request of the run.
    pub settled: bool,
}

impl CountedRequests {
    pub fn all_settled(counts: &[Self]) -> bool {
        counts.iter().all(|count| count.settled)
    }

    fn tally(revision: &Revision, route: &Route, counts: &[Self]) -> Option<(u64, u64)> {
        let mut observed = 0_u64;
        let mut failures = 0_u64;
        for count in counts
            .iter()
            .filter(|c| &c.route == route && &c.revision == revision)
        {
            observed = observed.checked_add(count.requests)?;
            if count.http_status.is_5xx() {
                failures = failures.checked_add(count.requests)?;
            }
        }
        Some((observed, failures))
    }
}

impl RouteObservation {
    /// Replaces span counts with request counts, retaining span evidence and durations.
    /// An unrepresentable total leaves both sides below every positive sample floor.
    pub fn counted(mut self, counts: &[CountedRequests]) -> Self {
        if self.apply_counts(counts).is_none() {
            for side in [
                &mut self.observation.baseline,
                &mut self.observation.candidate,
            ] {
                side.observed = 0;
                side.http_5xx = 0;
            }
        }
        self
    }

    pub(crate) fn apply_counts(&mut self, counts: &[CountedRequests]) -> Option<()> {
        let baseline = &mut self.observation.baseline;
        let candidate = &mut self.observation.candidate;
        let base = CountedRequests::tally(&baseline.revision, &self.route, counts)?;
        let cand = CountedRequests::tally(&candidate.revision, &self.route, counts)?;
        (baseline.observed, baseline.http_5xx) = base;
        (candidate.observed, candidate.http_5xx) = cand;
        Some(())
    }
}

/// A point in time, such as the start of a span, in nanoseconds since the Unix epoch in UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp(i64);

impl Timestamp {
    pub fn from_unix_nanos(nanos: i64) -> Self {
        Self(nanos)
    }

    pub fn unix_nanos(self) -> i64 {
        self.0
    }
}

/// RFC 3339 in UTC with nine fraction digits, such as `2026-11-29T02:54:07.224467000Z`.
/// Every value has the same length, so the text sorts in the order of the times.
impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const NANOS_PER_SECOND: i64 = 1_000_000_000;
        const SECONDS_PER_DAY: i64 = 86_400;
        let seconds = self.0.div_euclid(NANOS_PER_SECOND);
        let nanos = self.0.rem_euclid(NANOS_PER_SECOND);
        let (year, month, day) = civil_from_days(seconds.div_euclid(SECONDS_PER_DAY));
        let second_of_day = seconds.rem_euclid(SECONDS_PER_DAY);
        write!(
            f,
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{nanos:09}Z",
            second_of_day / 3600,
            second_of_day / 60 % 60,
            second_of_day % 60,
        )
    }
}

/// Reads an RFC 3339 time with an offset, such as `2026-12-05T10:00:00+09:00` or
/// `2026-12-05T01:00:00.5Z`: a four-digit year, `T` and `Z` in capitals, 1 to 9 fraction
/// digits, and no leap second. The instant must fit the range of `Timestamp`, from 1677 to
/// 2262.
impl FromStr for Timestamp {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        const ERROR: &str = "the time must be RFC 3339 with an offset, such as 2026-12-05T10:00:00+09:00 or 2026-12-05T01:00:00Z, between 1677 and 2262";
        read_rfc_3339(text)
            .and_then(|nanos| i64::try_from(nanos).ok())
            .map(Self)
            .ok_or_else(|| ERROR.to_owned())
    }
}

fn read_rfc_3339(text: &str) -> Option<i128> {
    let digits = |part: &str| -> Option<i64> {
        if !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) {
            part.parse().ok()
        } else {
            None
        }
    };
    let (date, rest) = text.split_once('T')?;
    let mut date_parts = date.split('-');
    let (year, month, day) = (date_parts.next()?, date_parts.next()?, date_parts.next()?);
    if date_parts.next().is_some() || year.len() != 4 || month.len() != 2 || day.len() != 2 {
        return None;
    }
    let (year, month, day) = (digits(year)?, digits(month)?, digits(day)?);
    let (clock, offset_seconds) = match rest.strip_suffix('Z') {
        Some(clock) => (clock, 0),
        None => {
            let at = rest.len().checked_sub(6)?;
            let (clock, offset) = (rest.get(..at)?, rest.get(at..)?);
            let sign = match offset.as_bytes().first()? {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let (hours, minutes) = offset.get(1..)?.split_once(':')?;
            if hours.len() != 2 {
                return None;
            }
            let (hours, minutes) = (digits(hours)?, digits(minutes)?);
            if hours > 23 || minutes > 59 {
                return None;
            }
            (clock, sign * (hours * 3600 + minutes * 60))
        }
    };
    let (clock, fraction) = match clock.split_once('.') {
        Some((clock, fraction)) if (1..=9).contains(&fraction.len()) => (
            clock,
            digits(fraction)? * 10i64.pow(9 - u32::try_from(fraction.len()).ok()?),
        ),
        Some(_) => return None,
        None => (clock, 0),
    };
    let mut clock_parts = clock.split(':');
    let (hour, minute, second) = (
        clock_parts.next()?,
        clock_parts.next()?,
        clock_parts.next()?,
    );
    if clock_parts.next().is_some() || [hour, minute, second].iter().any(|p| p.len() != 2) {
        return None;
    }
    let (hour, minute, second) = (digits(hour)?, digits(minute)?, digits(second)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_days = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if !(1..=month_days).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let seconds = days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second
        - offset_seconds;
    Some(i128::from(seconds) * 1_000_000_000 + i128::from(fraction))
}

/// The count of days since 1970-01-01 of a proleptic Gregorian date, by the
/// `days_from_civil` algorithm of Howard Hinnant.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month_from_march = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_from_march + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The time window of live traffic that `compare --live` judges: from `start`, inclusive, to
/// `end`, exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveWindow {
    start: Timestamp,
    end: Timestamp,
}

impl LiveWindow {
    /// The window of `length_ns` nanoseconds that ends at `end`, or `None` when its start is
    /// before the first instant of `Timestamp`.
    pub fn ending(end: Timestamp, length_ns: u64) -> Option<Self> {
        let length = i64::try_from(length_ns).ok()?;
        let start = end.0.checked_sub(length)?;
        Some(Self {
            start: Timestamp(start),
            end,
        })
    }

    pub fn start(self) -> Timestamp {
        self.start
    }

    pub fn end(self) -> Timestamp {
        self.end
    }
}

/// The proleptic Gregorian year, month, and day of a count of days since 1970-01-01, by the
/// `civil_from_days` algorithm of Howard Hinnant.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A SERVER span and when it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedSpan {
    pub span: ServerSpan,
    pub start_time: Timestamp,
}

/// The tally of one revision and the start times of its first and last span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionSummary {
    pub tally: RevisionTally,
    pub first_seen: Timestamp,
    pub last_seen: Timestamp,
}

impl RevisionSummary {
    /// One summary per revision of `spans`, ordered by `first_seen` and then by revision, so
    /// the oldest revision comes first. Each span counts once, so the spans must be distinct.
    pub fn from_spans(spans: &[TimedSpan]) -> Vec<Self> {
        let mut by_revision: BTreeMap<&Revision, Self> = BTreeMap::new();
        for TimedSpan { span, start_time } in spans {
            let summary = by_revision.entry(&span.revision).or_insert_with(|| Self {
                tally: RevisionTally {
                    revision: span.revision.clone(),
                    observed: 0,
                    http_5xx: 0,
                },
                first_seen: *start_time,
                last_seen: *start_time,
            });
            summary.tally.observed += 1;
            summary.tally.http_5xx += u64::from(span.is_5xx());
            summary.first_seen = summary.first_seen.min(*start_time);
            summary.last_seen = summary.last_seen.max(*start_time);
        }
        let mut summaries: Vec<Self> = by_revision.into_values().collect();
        summaries.sort_by(|a, b| {
            (a.first_seen, &a.tally.revision).cmp(&(b.first_seen, &b.tally.revision))
        });
        summaries
    }
}

/// What the Kubernetes API reports about the ReplicaSet of one revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplicaSetState {
    /// The `deployment.kubernetes.io/revision` annotation. The Deployment controller gives
    /// each new Pod template the next number, and a template that comes back gets a new one.
    pub revision: NonZeroU64,
    /// `spec.replicas`, the Pods that the Deployment wants of this revision.
    pub replicas: u32,
    /// `status.readyReplicas`, the Pods of this revision that are ready.
    pub ready_replicas: u32,
}

/// A ReplicaSet of a Deployment: its `pod-template-hash` and its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterRevision {
    pub revision: Revision,
    pub replica_set: ReplicaSetState,
}

/// A revision that served spans, with its ReplicaSet when the cluster still has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterSummary {
    pub summary: RevisionSummary,
    pub replica_set: Option<ReplicaSetState>,
}

/// The revisions of a Deployment from its spans and from its ReplicaSets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterView {
    /// Every revision that served spans, in the order of the summaries.
    pub revisions: Vec<ClusterSummary>,
    /// The ReplicaSets whose revision served no span, ordered by ReplicaSet revision and then
    /// by hash.
    pub without_spans: Vec<ClusterRevision>,
}

impl ClusterView {
    /// Gives each summary the ReplicaSet with its hash, and lists the other ReplicaSets
    /// apart. The hashes of `replica_sets` must be distinct.
    pub fn join(summaries: Vec<RevisionSummary>, replica_sets: &[ClusterRevision]) -> Self {
        let mut by_hash: BTreeMap<&Revision, &ClusterRevision> =
            replica_sets.iter().map(|r| (&r.revision, r)).collect();
        let revisions = summaries
            .into_iter()
            .map(|summary| ClusterSummary {
                replica_set: by_hash
                    .remove(&summary.tally.revision)
                    .map(|r| r.replica_set),
                summary,
            })
            .collect();
        let mut without_spans: Vec<ClusterRevision> = by_hash.into_values().cloned().collect();
        without_spans.sort_by(|a, b| {
            (a.replica_set.revision, &a.revision).cmp(&(b.replica_set.revision, &b.revision))
        });
        Self {
            revisions,
            without_spans,
        }
    }
}

/// A Deployment and the ReplicaSets that it controls, as the Kubernetes API reports them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rollout {
    /// The `deployment.kubernetes.io/revision` annotation of the Deployment, the revision of
    /// its Pod template, or `None` when it is not a whole number above 0.
    pub revision: Option<NonZeroU64>,
    /// The `metadata.generation` of the Deployment, which changes with each change of its
    /// spec.
    pub generation: Option<i64>,
    pub replica_sets: Vec<ClusterRevision>,
}

/// Why a Deployment has no rollout in progress for `compare` to judge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoRollout {
    /// The Deployment carries no revision number.
    NoRevision,
    /// No ReplicaSet carries the revision number of the Deployment.
    NoCandidate(NonZeroU64),
    /// No ReplicaSet below the revision number of the Deployment wants a Pod.
    NoBaseline(NonZeroU64),
}

impl NoRollout {
    /// The text of `cluster_failed` for the Deployment `deployment`.
    pub fn message(self, deployment: &DeploymentName) -> String {
        match self {
            Self::NoRevision => format!(
                "Deployment {deployment} has no annotation deployment.kubernetes.io/revision that is a whole number above 0"
            ),
            Self::NoCandidate(revision) => {
                format!("Deployment {deployment} has no ReplicaSet of its revision {revision}")
            }
            Self::NoBaseline(revision) => format!(
                "no rollout is in progress: no ReplicaSet of Deployment {deployment} below revision {revision} has replicas"
            ),
        }
    }
}

/// What `gate` does to the Deployment once `compare` has judged its rollout in progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateAction {
    /// Resume the rollout: the candidate passed.
    Resume,
    /// Put the Pod template of the baseline back and resume: the candidate is a regression.
    Undo,
    /// Leave the Deployment as it is: there is no verdict.
    Nothing,
}

/// What one run of `gate` did: the action after the verdict, whether it was written to the
/// Deployment, and the requests it sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateRun {
    pub action: GateAction,
    pub dry_run: bool,
    pub applied: bool,
    pub requested: u64,
    pub sent: u64,
    pub answered: u64,
}

/// The ReplicaSets of the two revisions that `compare` judges, and whether the cluster chose
/// the revisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClusterSides {
    pub chose_revisions: bool,
    pub baseline: Option<ReplicaSetState>,
    pub candidate: Option<ReplicaSetState>,
}

impl Rollout {
    /// The baseline and the candidate of the rollout in progress. The candidate is the
    /// ReplicaSet of the revision of the Deployment. The baseline is the ReplicaSet of the
    /// highest lower revision whose `spec.replicas` is above 0. A ReplicaSet scaled to 0 is
    /// never a baseline.
    pub fn in_progress(&self) -> Result<(&ClusterRevision, &ClusterRevision), NoRollout> {
        let number = self.revision.ok_or(NoRollout::NoRevision)?;
        let candidate = self
            .replica_sets
            .iter()
            .find(|r| r.replica_set.revision == number)
            .ok_or(NoRollout::NoCandidate(number))?;
        let baseline = self
            .replica_sets
            .iter()
            .filter(|r| r.replica_set.revision < number && r.replica_set.replicas > 0)
            .max_by_key(|r| r.replica_set.revision)
            .ok_or(NoRollout::NoBaseline(number))?;
        Ok((baseline, candidate))
    }

    /// The ReplicaSet of `baseline` and of `candidate`, `None` for a revision without one.
    pub fn sides(
        &self,
        baseline: &Revision,
        candidate: &Revision,
        chose_revisions: bool,
    ) -> ClusterSides {
        let of = |revision: &Revision| {
            self.replica_sets
                .iter()
                .find(|r| &r.revision == revision)
                .map(|r| r.replica_set)
        };
        ClusterSides {
            chose_revisions,
            baseline: of(baseline),
            candidate: of(candidate),
        }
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

    fn at(text: &str) -> Result<Timestamp, String> {
        text.parse::<Timestamp>()
    }

    #[test]
    fn a_time_with_an_offset_is_the_same_instant_in_utc() {
        let utc = at("2026-12-05T01:02:03.5Z").unwrap();
        assert_eq!(utc.to_string(), "2026-12-05T01:02:03.500000000Z");
        assert_eq!(at("2026-12-05T10:02:03.500+09:00").unwrap(), utc);
        assert_eq!(at("2026-12-04T20:32:03.5-04:30").unwrap(), utc);
        assert_eq!(at("2026-12-05T01:02:03.5+00:00").unwrap(), utc);
        assert_eq!(
            at("1969-12-31T23:59:59.999999999Z").unwrap(),
            Timestamp::from_unix_nanos(-1)
        );
        assert_eq!(
            at("2028-02-29T00:00:00Z").unwrap().to_string(),
            "2028-02-29T00:00:00.000000000Z"
        );
    }

    #[test]
    fn a_time_outside_rfc_3339_is_refused() {
        for text in [
            "",
            "2026-12-05",
            "2026-12-05T01:02:03",
            "2026-12-05 01:02:03Z",
            "2026-12-05t01:02:03Z",
            "2026-12-05T01:02:03z",
            "2026-12-05T01:02:03.Z",
            "2026-12-05T01:02:03.1234567890Z",
            "2026-12-05T01:02:03+0900",
            "2026-12-05T01:02:03+24:00",
            "2026-12-05T01:02:03+09:60",
            "2026-13-05T01:02:03Z",
            "2026-02-29T01:02:03Z",
            "2026-12-32T01:02:03Z",
            "2026-12-05T24:00:00Z",
            "2026-12-05T01:60:00Z",
            "2026-12-05T01:02:60Z",
            "+2026-12-05T01:02:03Z",
            "2026-12-05T01:02:03Z ",
            "２026-12-05T01:02:03Z",
            "2026-1-05T01:02:03Z",
            "9999-12-31T23:59:59Z",
            "1677-09-21T00:12:43Z",
            "+026-12-05T01:02:03Z",
            "2026-12-05-07T01:02:03Z",
            "2026-12-05T01:02:03:04Z",
            "2026-12-05T01:02:03.+1Z",
            "2026-12-05T01:02:03+009:0",
            "2026-04-31T01:02:03Z",
            "2026-06-31T01:02:03Z",
            "2026-09-31T01:02:03Z",
            "2026-11-31T01:02:03Z",
            "2025-02-29T01:02:03Z",
            "1900-02-29T01:02:03Z",
            "2100-02-29T01:02:03Z",
        ] {
            let error = at(text).unwrap_err();
            assert!(error.contains("RFC 3339"), "{text:?}: {error}");
        }
    }

    #[test]
    fn the_last_day_of_each_month_and_the_widest_offsets_are_accepted() {
        for (text, unix_seconds) in [
            ("2026-04-30T00:00:00Z", 1_777_507_200),
            ("2026-12-31T00:00:00Z", 1_798_675_200),
            ("2024-02-29T00:00:00Z", 1_709_164_800),
            ("2000-02-29T00:00:00Z", 951_782_400),
            ("2026-12-05T00:00:00+23:00", 1_796_346_000),
            ("2026-12-05T00:00:00-00:59", 1_796_432_340),
        ] {
            assert_eq!(
                at(text),
                Ok(Timestamp::from_unix_nanos(unix_seconds * 1_000_000_000)),
                "{text}"
            );
        }
    }

    #[test]
    fn the_last_and_first_instants_that_fit_are_accepted() {
        assert_eq!(
            at("2262-04-11T23:47:16.854775807Z").unwrap(),
            Timestamp::from_unix_nanos(i64::MAX)
        );
        assert_eq!(
            at("1677-09-21T00:12:43.145224192Z").unwrap(),
            Timestamp::from_unix_nanos(i64::MIN)
        );
    }

    #[test]
    fn a_live_window_ends_at_its_end_and_lasts_its_length() {
        let end = at("2026-12-05T01:10:00Z").unwrap();
        let window = LiveWindow::ending(end, 600_000_000_000).unwrap();
        assert_eq!(window.start().to_string(), "2026-12-05T01:00:00.000000000Z");
        assert_eq!(window.end(), end);
        assert!(LiveWindow::ending(Timestamp::from_unix_nanos(i64::MIN + 5), 6).is_none());
        assert_eq!(
            LiveWindow::ending(Timestamp::from_unix_nanos(i64::MIN + 6), 6).map(|w| w.start()),
            Some(Timestamp::from_unix_nanos(i64::MIN))
        );
        assert!(LiveWindow::ending(end, u64::MAX).is_none());
    }

    fn routes(names: &[&str]) -> Result<Routes, String> {
        Routes::new(names.iter().map(|name| name.parse().unwrap()).collect())
    }

    #[test]
    fn routes_keep_the_order_given_and_find_each_by_its_name() {
        let given = ["GET /checkout", "POST /cart", "GET /"];
        let routes = routes(&given).unwrap();
        let names: Vec<&str> = routes.as_slice().iter().map(Route::as_str).collect();
        assert_eq!(names, given);
        for name in given {
            assert_eq!(routes.find(name).map(Route::as_str), Some(name));
        }
        assert_eq!(routes.find("GET /health"), None);
        assert_eq!(routes.find("get /checkout"), None);
    }

    #[test]
    fn a_route_given_twice_is_an_error_that_names_it() {
        assert_eq!(
            routes(&["GET /checkout", "POST /cart", "GET /checkout"]),
            Err("--route 'GET /checkout' is given twice".to_owned())
        );
    }

    #[test]
    fn one_to_32_routes_are_accepted_and_none_or_33_are_not() {
        let names: Vec<String> = (0..=Routes::MAX).map(|i| format!("GET /{i}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        assert!(routes(names.get(..1).unwrap()).is_ok());
        assert!(routes(names.get(..Routes::MAX).unwrap()).is_ok());
        assert_eq!(
            routes(&names),
            Err("at most 32 --route values, got 33".to_owned())
        );
        assert_eq!(routes(&[]), Err("give at least one --route".to_owned()));
    }

    #[test]
    fn each_route_observes_only_the_spans_of_its_name() {
        let span = |route: &str, trace: u128, revision: &str, status: u16| RoutedSpan {
            route: route.parse().unwrap(),
            span: ServerSpan {
                trace_id: TraceId::from(trace),
                span_id: "0000000000000001".parse().unwrap(),
                revision: revision.parse().unwrap(),
                http_status: HttpStatus::try_from(status).unwrap(),
                duration_ns: None,
            },
        };
        let spans = [
            span("GET /a", 1, "base", 200),
            span("GET /b", 2, "cand", 500),
            span("GET /a", 3, "cand", 503),
            span("GET /a", 4, "cand", 200),
        ];
        let observed = RouteObservation::of_routes(
            &routes(&["GET /b", "GET /a", "GET /c"]).unwrap(),
            &"base".parse().unwrap(),
            &"cand".parse().unwrap(),
            &spans,
        );
        let counts: Vec<(&str, u64, u64, u64, usize)> = observed
            .iter()
            .map(|o| {
                (
                    o.route.as_str(),
                    o.observation.baseline.observed,
                    o.observation.candidate.observed,
                    o.observation.candidate.http_5xx,
                    o.observation.candidate_failures.len(),
                )
            })
            .collect();
        assert_eq!(
            counts,
            [
                ("GET /b", 0, 1, 1, 1),
                ("GET /a", 1, 2, 1, 1),
                ("GET /c", 0, 0, 0, 0)
            ]
        );
    }

    #[test]
    fn an_overflow_holds_only_the_affected_route_and_never_uses_span_counts() {
        let base = "base".parse::<Revision>().unwrap();
        let cand = "cand".parse::<Revision>().unwrap();
        let row = |name: &str, revision: &Revision, requests| CountedRequests {
            route: name.parse().unwrap(),
            revision: revision.clone(),
            http_status: HttpStatus::try_from(503).unwrap(),
            requests,
            settled: true,
        };
        let counts = [
            row("GET /a", &base, 1),
            row("GET /a", &cand, u64::MAX),
            row("GET /a", &cand, 1),
            row("GET /b", &base, u64::MAX),
            row("GET /b", &cand, u64::MAX),
        ];
        let routes = routes(&["GET /a", "GET /b"]).unwrap();
        let mut observed = RouteObservation::of_routes(&routes, &base, &cand, &[]);
        let valid = observed.pop().unwrap().counted(&counts).observation;
        assert_eq!(valid.baseline.observed, u64::MAX);
        assert_eq!(valid.candidate.http_5xx, u64::MAX);
        let mut invalid = observed.pop().unwrap();
        for side in [
            &mut invalid.observation.baseline,
            &mut invalid.observation.candidate,
        ] {
            side.observed = 10;
            side.http_5xx = 1;
        }
        let held = invalid.counted(&counts).observation;
        for side in [held.baseline, held.candidate] {
            assert_eq!((side.observed, side.http_5xx), (0, 0));
        }
    }

    #[test]
    fn counted_requests_replace_the_tallies_and_keep_the_evidence_of_the_spans() {
        let failing = RoutedSpan {
            route: "GET /a".parse().unwrap(),
            span: ServerSpan {
                trace_id: TraceId::from(9),
                span_id: "0000000000000001".parse().unwrap(),
                revision: "cand".parse().unwrap(),
                http_status: HttpStatus::try_from(503).unwrap(),
                duration_ns: Some(7),
            },
        };
        let count = |route: &str, revision: &str, status: u16, requests: u64| CountedRequests {
            route: route.parse().unwrap(),
            revision: revision.parse().unwrap(),
            http_status: HttpStatus::try_from(status).unwrap(),
            requests,
            settled: true,
        };
        let counts = [
            count("GET /a", "base", 200, 90),
            count("GET /a", "base", 500, 0),
            count("GET /a", "base", 404, 10),
            count("GET /a", "cand", 200, 88),
            count("GET /a", "cand", 503, 7),
            count("GET /a", "cand", 500, 5),
            count("GET /b", "cand", 500, 40),
        ];
        let observed = RouteObservation::of_routes(
            &routes(&["GET /a", "GET /c"]).unwrap(),
            &"base".parse().unwrap(),
            &"cand".parse().unwrap(),
            std::slice::from_ref(&failing),
        );

        let counted: Vec<RouteObservation> =
            observed.into_iter().map(|o| o.counted(&counts)).collect();

        let tallies: Vec<(&str, u64, u64, u64, u64)> = counted
            .iter()
            .map(|o| {
                (
                    o.route.as_str(),
                    o.observation.baseline.observed,
                    o.observation.baseline.http_5xx,
                    o.observation.candidate.observed,
                    o.observation.candidate.http_5xx,
                )
            })
            .collect();
        assert_eq!(
            tallies,
            [("GET /a", 100, 0, 100, 12), ("GET /c", 0, 0, 0, 0)]
        );
        let first = &counted.first().unwrap().observation;
        assert_eq!(first.candidate_failures, [failing.span]);
        assert_eq!(first.baseline.revision.as_str(), "base");
        assert_eq!(first.candidate.revision.as_str(), "cand");
    }

    #[test]
    fn counts_are_settled_only_when_every_series_reached_the_end_of_the_window() {
        let count = |settled: bool| CountedRequests {
            route: "GET /a".parse().unwrap(),
            revision: "base".parse().unwrap(),
            http_status: HttpStatus::try_from(200).unwrap(),
            requests: 1,
            settled,
        };
        assert!(CountedRequests::all_settled(&[]));
        assert!(CountedRequests::all_settled(&[count(true), count(true)]));
        assert!(!CountedRequests::all_settled(&[count(true), count(false)]));
        assert!(!CountedRequests::all_settled(&[count(false), count(true)]));
    }

    #[test]
    fn an_identifier_is_1_to_255_ascii_letters_digits_and_underscores() {
        for name in ["otel", "otel_traces", "_", "T2", &"a".repeat(255)] {
            assert_eq!(name.parse::<Identifier>().unwrap().as_str(), name);
        }
        for name in [
            "",
            &"a".repeat(256),
            "otel.otel_traces",
            "otel-traces",
            "a b",
            "x;DROP",
            "t`",
            "t'",
            "t\"",
            "t\\",
            "caf\u{e9}",
            "\u{0}",
        ] {
            assert!(name.parse::<Identifier>().is_err(), "{name:?} was accepted");
        }
    }

    #[test]
    fn an_attribute_name_is_a_dotted_key_and_may_hold_a_label_key_with_a_slash() {
        for name in [
            "status",
            "http.response.status_code",
            "k8s.pod.label.pod-template-hash",
            "k8s.pod.label.app.kubernetes.io/version",
            "revgate.run_id",
            &"a".repeat(255),
        ] {
            assert_eq!(name.parse::<AttributeName>().unwrap().as_str(), name);
        }
        for name in [
            "",
            &"a".repeat(256),
            "a b",
            "a'b",
            "a\"b",
            "a\\b",
            "a[0]",
            "{run_id:String}",
            "caf\u{e9}",
            "a\u{0}",
        ] {
            assert!(
                name.parse::<AttributeName>().is_err(),
                "{name:?} was accepted"
            );
        }
    }

    #[test]
    fn the_default_attributes_are_the_names_that_revgate_always_read() {
        let names = AttributeNames::default();
        assert_eq!(names.revision.as_str(), "k8s.pod.label.pod-template-hash");
        assert_eq!(names.run_id.as_str(), "revgate.run_id");
        assert_eq!(names.status.as_str(), "http.response.status_code");
    }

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
    fn a_max_p95_increase_takes_the_digits_of_a_max_delta_and_names_its_own_flag() {
        let limit = "20.5".parse::<MaxP95IncreasePct>().unwrap();
        assert_eq!((limit.mantissa(), limit.fraction_digits()), (205, 1));
        assert_eq!(limit.nearest_f64(), 20.5);
        let error = "-20".parse::<MaxP95IncreasePct>().unwrap_err();
        assert!(
            error.starts_with("max p95 increase must be digits"),
            "{error}"
        );
        let error = "-5".parse::<MaxDeltaPp>().unwrap_err();
        assert!(error.starts_with("max delta must be digits"), "{error}");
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

    #[test]
    fn a_start_time_is_rfc_3339_in_utc_with_nine_fraction_digits() {
        for (nanos, text) in [
            (0, "1970-01-01T00:00:00.000000000Z"),
            (-1, "1969-12-31T23:59:59.999999999Z"),
            (1_795_920_847_224_467_000, "2026-11-29T02:54:07.224467000Z"),
            (1_795_920_847_224_467_001, "2026-11-29T02:54:07.224467001Z"),
            (1_700_000_000_000_000_000, "2023-11-14T22:13:20.000000000Z"),
            (951_782_400_000_000_000, "2000-02-29T00:00:00.000000000Z"),
            (951_868_799_999_999_999, "2000-02-29T23:59:59.999999999Z"),
            (951_868_800_000_000_000, "2000-03-01T00:00:00.000000000Z"),
            (1_709_164_800_000_000_000, "2024-02-29T00:00:00.000000000Z"),
            (4_107_542_399_000_000_000, "2100-02-28T23:59:59.000000000Z"),
            (4_107_542_400_000_000_000, "2100-03-01T00:00:00.000000000Z"),
            (1_704_067_199_000_000_000, "2023-12-31T23:59:59.000000000Z"),
            (1_704_067_200_000_000_000, "2024-01-01T00:00:00.000000000Z"),
            (i64::MAX, "2262-04-11T23:47:16.854775807Z"),
            (i64::MIN, "1677-09-21T00:12:43.145224192Z"),
        ] {
            assert_eq!(
                Timestamp::from_unix_nanos(nanos).to_string(),
                text,
                "{nanos}"
            );
        }
    }

    fn timed(trace: u8, revision: &str, http_status: u16, start: i64) -> TimedSpan {
        TimedSpan {
            span: ServerSpan {
                trace_id: format!("{trace:032x}").parse().unwrap(),
                span_id: format!("{trace:016x}").parse().unwrap(),
                revision: revision.parse().unwrap(),
                http_status: HttpStatus::try_from(http_status).unwrap(),
                duration_ns: None,
            },
            start_time: Timestamp::from_unix_nanos(start),
        }
    }

    fn summary(
        revision: &str,
        observed: u64,
        http_5xx: u64,
        first: i64,
        last: i64,
    ) -> RevisionSummary {
        RevisionSummary {
            tally: RevisionTally {
                revision: revision.parse().unwrap(),
                observed,
                http_5xx,
            },
            first_seen: Timestamp::from_unix_nanos(first),
            last_seen: Timestamp::from_unix_nanos(last),
        }
    }

    #[test]
    fn the_older_revision_comes_first_whatever_its_name() {
        let spans = [
            timed(1, "75bc9649b6", 200, 50),
            timed(2, "64b8d95f77", 503, 70),
            timed(3, "75bc9649b6", 500, 10),
            timed(4, "64b8d95f77", 200, 60),
            timed(5, "75bc9649b6", 200, 30),
        ];
        assert_eq!(
            RevisionSummary::from_spans(&spans),
            vec![
                summary("75bc9649b6", 3, 1, 10, 50),
                summary("64b8d95f77", 2, 1, 60, 70),
            ]
        );
    }

    #[test]
    fn revisions_that_start_together_are_ordered_by_name() {
        let spans = [
            timed(1, "b", 200, 5),
            timed(2, "a", 200, 9),
            timed(3, "a", 200, 5),
            timed(4, "c", 200, 4),
        ];
        assert_eq!(
            RevisionSummary::from_spans(&spans),
            vec![
                summary("c", 1, 0, 4, 4),
                summary("a", 2, 0, 5, 9),
                summary("b", 1, 0, 5, 5),
            ]
        );
    }

    #[test]
    fn no_spans_give_no_revisions() {
        assert_eq!(RevisionSummary::from_spans(&[]), Vec::new());
    }

    fn replica_set(hash: &str, revision: u64, replicas: u32, ready: u32) -> ClusterRevision {
        ClusterRevision {
            revision: hash.parse().unwrap(),
            replica_set: ReplicaSetState {
                revision: NonZeroU64::new(revision).unwrap(),
                replicas,
                ready_replicas: ready,
            },
        }
    }

    #[test]
    fn each_revision_gets_its_replica_set_and_the_others_are_listed_apart() {
        let summaries = [
            summary("75bc9649b6", 3, 1, 10, 50),
            summary("64b8d95f77", 2, 1, 60, 70),
            summary("5d4f8c7b9a", 1, 0, 80, 80),
        ];
        let replica_sets = [
            replica_set("9c8b7a6d5e", 4, 1, 0),
            replica_set("64b8d95f77", 3, 1, 1),
            replica_set("11aa22bb33", 1, 0, 0),
            replica_set("75bc9649b6", 2, 2, 2),
        ];
        let view = ClusterView::join(summaries.to_vec(), &replica_sets);
        assert_eq!(
            view.revisions,
            vec![
                ClusterSummary {
                    summary: summaries[0].clone(),
                    replica_set: Some(replica_sets[3].replica_set),
                },
                ClusterSummary {
                    summary: summaries[1].clone(),
                    replica_set: Some(replica_sets[1].replica_set),
                },
                ClusterSummary {
                    summary: summaries[2].clone(),
                    replica_set: None,
                },
            ]
        );
        assert_eq!(
            view.without_spans,
            vec![replica_sets[2].clone(), replica_sets[0].clone()]
        );
    }

    #[test]
    fn replica_sets_of_one_revision_number_are_ordered_by_hash() {
        let replica_sets = [replica_set("b", 1, 0, 0), replica_set("a", 1, 0, 0)];
        assert_eq!(
            ClusterView::join(Vec::new(), &replica_sets).without_spans,
            vec![replica_sets[1].clone(), replica_sets[0].clone()]
        );
    }

    fn rollout(revision: Option<u64>, replica_sets: &[ClusterRevision]) -> Rollout {
        Rollout {
            generation: Some(1),
            revision: revision.and_then(NonZeroU64::new),
            replica_sets: replica_sets.to_vec(),
        }
    }

    fn hashes(pair: (&ClusterRevision, &ClusterRevision)) -> (String, String) {
        (pair.0.revision.to_string(), pair.1.revision.to_string())
    }

    #[test]
    fn the_rollout_in_progress_is_the_revision_of_the_deployment_and_the_highest_lower_one_with_replicas()
     {
        let replica_sets = [
            replica_set("e", 6, 0, 0),
            replica_set("d", 5, 1, 0),
            replica_set("c", 4, 0, 0),
            replica_set("b", 3, 2, 2),
            replica_set("a", 2, 3, 3),
        ];
        assert_eq!(
            rollout(Some(5), &replica_sets).in_progress().map(hashes),
            Ok(("b".to_owned(), "d".to_owned()))
        );
        assert_eq!(
            rollout(Some(3), &replica_sets).in_progress().map(hashes),
            Ok(("a".to_owned(), "b".to_owned()))
        );
        assert_eq!(
            rollout(Some(6), &replica_sets).in_progress().map(hashes),
            Ok(("d".to_owned(), "e".to_owned()))
        );
    }

    #[test]
    fn no_rollout_is_in_progress_without_a_candidate_or_a_baseline() {
        let replica_sets = [replica_set("b", 2, 2, 2), replica_set("a", 1, 0, 0)];
        let two = NonZeroU64::new(2).unwrap();
        let three = NonZeroU64::new(3).unwrap();
        assert_eq!(
            rollout(None, &replica_sets).in_progress(),
            Err(NoRollout::NoRevision)
        );
        assert_eq!(
            rollout(Some(3), &replica_sets).in_progress(),
            Err(NoRollout::NoCandidate(three))
        );
        assert_eq!(
            rollout(Some(2), &replica_sets).in_progress(),
            Err(NoRollout::NoBaseline(two))
        );
        assert_eq!(
            rollout(Some(1), &replica_sets).in_progress(),
            Err(NoRollout::NoBaseline(NonZeroU64::MIN))
        );
    }

    #[test]
    fn each_reason_names_the_deployment() {
        let deployment: DeploymentName = "checkout".parse().unwrap();
        let four = NonZeroU64::new(4).unwrap();
        assert_eq!(
            NoRollout::NoRevision.message(&deployment),
            "Deployment checkout has no annotation deployment.kubernetes.io/revision that is a whole number above 0"
        );
        assert_eq!(
            NoRollout::NoCandidate(four).message(&deployment),
            "Deployment checkout has no ReplicaSet of its revision 4"
        );
        assert_eq!(
            NoRollout::NoBaseline(four).message(&deployment),
            "no rollout is in progress: no ReplicaSet of Deployment checkout below revision 4 has replicas"
        );
    }

    #[test]
    fn the_sides_carry_the_replica_set_of_each_revision_that_has_one() {
        let replica_sets = [replica_set("b", 2, 2, 1), replica_set("a", 1, 0, 0)];
        let found = rollout(Some(2), &replica_sets);
        let a: Revision = "a".parse().unwrap();
        let b: Revision = "b".parse().unwrap();
        let z: Revision = "z".parse().unwrap();
        assert_eq!(
            found.sides(&a, &b, true),
            ClusterSides {
                chose_revisions: true,
                baseline: Some(replica_sets[1].replica_set),
                candidate: Some(replica_sets[0].replica_set),
            }
        );
        assert_eq!(
            found.sides(&z, &a, false),
            ClusterSides {
                chose_revisions: false,
                baseline: None,
                candidate: Some(replica_sets[1].replica_set),
            }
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

    fn config() -> Config {
        Config {
            failure_persistence: None,
            ..Config::default()
        }
    }

    fn route_names() -> impl Strategy<Value = Vec<String>> {
        prop_oneof![0..=Routes::MAX + 2, Routes::MAX - 1..=Routes::MAX + 1]
            .prop_flat_map(|count| proptest::collection::btree_set("\\PC{1,8}", count))
            .prop_flat_map(|names| {
                let count = names.len();
                (
                    Just(names.into_iter().collect::<Vec<String>>()),
                    proptest::option::of(0..count.max(1)),
                )
            })
            .prop_map(|(mut names, twice)| {
                if let Some(again) = twice.and_then(|at| names.get(at).cloned()) {
                    names.push(again);
                }
                names
            })
            .prop_shuffle()
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn an_accepted_identifier_holds_only_its_characters(name in "\\PC{0,8}") {
            if let Ok(identifier) = name.parse::<Identifier>() {
                prop_assert_eq!(identifier.as_str(), name.as_str());
                prop_assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
            }
        }

        #[test]
        fn a_name_of_its_characters_is_an_identifier(name in "[A-Za-z0-9_]{1,255}") {
            prop_assert!(name.parse::<Identifier>().is_ok());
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
        fn an_attribute_name_is_accepted_exactly_when_it_has_allowed_characters_and_length(
            value in prop_oneof![candidates(), "[A-Za-z0-9./_-]{0,260}", "[a-z./' \\[\\]{}:]{0,12}"],
        ) {
            let valid = (1..=255).contains(&value.len())
                && value.chars().all(|c| is_token_char(c) || c == '/');
            match value.parse::<AttributeName>() {
                Ok(name) => {
                    prop_assert!(valid, "accepted {value:?}");
                    prop_assert_eq!(name.as_str(), value.as_str());
                    prop_assert!(sql_safe(name.as_str()));
                }
                Err(_) => prop_assert!(!valid, "rejected {value:?}"),
            }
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
        fn routes_are_accepted_exactly_when_there_are_1_to_32_distinct_ones(
            names in route_names(),
        ) {
            let given: Vec<Route> = names.iter().filter_map(|n| n.parse().ok()).collect();
            let distinct: BTreeSet<&str> = given.iter().map(Route::as_str).collect();
            let valid = (1..=Routes::MAX).contains(&given.len()) && distinct.len() == given.len();
            match Routes::new(given.clone()) {
                Ok(routes) => {
                    prop_assert!(valid, "accepted {given:?}");
                    prop_assert_eq!(routes.as_slice(), given.as_slice());
                }
                Err(_) => prop_assert!(!valid, "rejected {given:?}"),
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
        fn an_http_status_is_accepted_exactly_from_100_to_599(
            code in prop_oneof![
                any::<u16>(),
                90u16..610,
                proptest::sample::select(vec![99u16, 100, 599, 600]),
            ],
        ) {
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
                duration_ns: None,
            };
            prop_assert_eq!(span.is_5xx(), (500..600).contains(&code));
            prop_assert_eq!(span.http_status.is_5xx(), (500..600).contains(&code));
        }

        #[test]
        fn a_trace_id_made_from_a_number_is_that_number_in_32_lowercase_hex_digits(
            n in prop_oneof![any::<u128>(), Just(0u128), Just(1u128), Just(u128::MAX)],
        ) {
            let id = TraceId::from(n);
            prop_assert_eq!(id.as_str().len(), 32);
            prop_assert_eq!(u128::from_str_radix(id.as_str(), 16), Ok(n));
            prop_assert_eq!(id.as_str().parse::<TraceId>(), Ok(id.clone()));
        }

        #[test]
        fn route_batches_match_independent_observations(
            length in 1..=Routes::MAX,
            same_revision in any::<bool>(),
            rows in proptest::collection::vec((
                0..=Routes::MAX,
                0..3usize,
                prop_oneof![Just(200u16), Just(499), Just(500), Just(503)],
                proptest::option::of(0..1000u64),
                1u128..8,
            ), 0..100),
        ) {
            let names: Vec<Route> = (0..=Routes::MAX)
                .map(|i| format!("GET /{i}").parse().unwrap()).collect();
            let routes = Routes::new(names.iter().take(length).rev().cloned().collect()).unwrap();
            let revisions = ["blue", "green", "other"].map(|r| r.parse::<Revision>().unwrap());
            let baseline = &revisions[0];
            let candidate = if same_revision { baseline } else { &revisions[1] };
            let spans: Vec<_> = rows.into_iter().map(|(route, revision, status, duration_ns, id)| RoutedSpan {
                route: names[route].clone(),
                span: ServerSpan {
                    trace_id: TraceId::from(id),
                    span_id: format!("{id:016x}").parse().unwrap(),
                    revision: revisions[revision].clone(),
                    http_status: HttpStatus::try_from(status).unwrap(),
                    duration_ns,
                }
            }).collect();
            let actual = RouteObservation::of_routes(&routes, baseline, candidate, &spans);
            prop_assert_eq!(actual.len(), length);
            for (result, name) in actual.iter().zip(routes.as_slice()) {
                let matching: Vec<_> = spans.iter()
                    .filter(|s| &s.route == name)
                    .map(|s| s.span.clone())
                    .collect();
                prop_assert_eq!(&result.route, name);
                prop_assert_eq!(&result.observation, &Observation::from_spans(baseline, candidate, &matching));
            }
        }

        #[test]
        fn an_observation_counts_the_spans_of_each_revision(
            spans in proptest::collection::vec((0u8..3, 100u16..600, any::<u64>()), 0..60),
            with_durations in any::<bool>(),
            expected in 1u64..40,
        ) {
            let revisions = ["base", "cand", "other"].map(|r| r.parse::<Revision>().unwrap());
            let spans: Vec<ServerSpan> = spans
                .iter()
                .enumerate()
                .map(|(i, &(revision, http_status, duration_ns))| ServerSpan {
                    trace_id: format!("{i:032x}").parse().unwrap(),
                    span_id: format!("{i:016x}").parse().unwrap(),
                    revision: revisions[usize::from(revision)].clone(),
                    http_status: HttpStatus::try_from(http_status).unwrap(),
                    duration_ns: with_durations.then_some(duration_ns),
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
            for (durations, revision) in [
                (&observation.baseline_durations, baseline),
                (&observation.candidate_durations, candidate),
            ] {
                let mut want: Vec<u64> = spans
                    .iter()
                    .filter(|s| &s.revision == revision && !s.is_5xx())
                    .filter_map(|s| s.duration_ns)
                    .collect();
                want.sort_unstable();
                prop_assert_eq!(durations.as_slice(), want.as_slice());
                prop_assert_eq!(&Durations::of(revision, &spans), durations);
            }
            let expected = NonZeroU64::new(expected).unwrap();
            prop_assert_eq!(
                observation.is_sufficient(expected),
                observation.baseline.observed >= expected.get()
                    && observation.candidate.observed >= expected.get()
            );
        }

        #[test]
        fn a_start_time_reads_back_as_the_same_instant(nanos in start_nanos()) {
            let text = Timestamp::from_unix_nanos(nanos).to_string();
            prop_assert_eq!(read_rfc_3339(&text), Some(i128::from(nanos)), "{}", text);
        }

        #[test]
        fn a_timestamp_reads_back_from_its_text(nanos in any::<i64>()) {
            let time = Timestamp::from_unix_nanos(nanos);
            prop_assert_eq!(time.to_string().parse::<Timestamp>(), Ok(time));
        }

        #[test]
        fn parsing_agrees_with_the_reader_of_the_tests(text in "[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}\\.[0-9]{9}Z") {
            let expected = read_rfc_3339(&text).and_then(|n| i64::try_from(n).ok());
            prop_assert_eq!(text.parse::<Timestamp>().ok().map(Timestamp::unix_nanos), expected, "{}", text);
        }

        #[test]
        fn parsing_agrees_with_a_count_of_the_days_since_1970(
            (year, month, day) in (1678i64..=2261, 1i64..=12).prop_flat_map(|(year, month)| {
                (Just(year), Just(month), 1..=days_in_month(year, month))
            }),
            (hour, minute, second, nanos) in (0i64..24, 0i64..60, 0i64..60, 0i64..1_000_000_000),
            offset_minutes in -(23 * 60 + 59)..=(23 * 60 + 59i64),
        ) {
            let sign = if offset_minutes < 0 { '-' } else { '+' };
            let text = format!(
                "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{nanos:09}{sign}{:02}:{:02}",
                offset_minutes.abs() / 60,
                offset_minutes.abs() % 60,
            );
            let seconds = days_since_1970(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second
                - offset_minutes * 60;
            let expected = i128::from(seconds) * 1_000_000_000 + i128::from(nanos);
            prop_assert_eq!(
                text.parse::<Timestamp>().ok().map(|time| i128::from(time.unix_nanos())),
                Some(expected),
                "{}",
                text
            );
        }

        #[test]
        fn parsing_any_text_never_panics(text in "\\PC{0,40}") {
            let _ = text.parse::<Timestamp>();
        }

        #[test]
        fn start_times_sort_as_their_text_sorts(a in start_nanos(), b in start_nanos()) {
            let a_text = Timestamp::from_unix_nanos(a).to_string();
            let b_text = Timestamp::from_unix_nanos(b).to_string();
            prop_assert_eq!(a_text.cmp(&b_text), a.cmp(&b), "{} {}", a_text, b_text);
        }

        #[test]
        fn summaries_count_every_span_once_whatever_the_order(
            (spans, shuffled) in timed_spans().prop_flat_map(|spans| (Just(spans.clone()), Just(spans).prop_shuffle())),
        ) {
            let summaries = RevisionSummary::from_spans(&spans);
            prop_assert_eq!(&RevisionSummary::from_spans(&shuffled), &summaries);
            let plain: Vec<ServerSpan> = spans.iter().map(|s| s.span.clone()).collect();
            let revisions: BTreeSet<&Revision> = plain.iter().map(|s| &s.revision).collect();
            prop_assert_eq!(summaries.len(), revisions.len());
            for summary in &summaries {
                let revision = &summary.tally.revision;
                prop_assert_eq!(&summary.tally, &RevisionTally::count(revision, &plain));
                prop_assert!(summary.tally.http_5xx <= summary.tally.observed);
                let starts: Vec<Timestamp> = spans
                    .iter()
                    .filter(|s| &s.span.revision == revision)
                    .map(|s| s.start_time)
                    .collect();
                prop_assert_eq!(Some(summary.first_seen), starts.iter().min().copied());
                prop_assert_eq!(Some(summary.last_seen), starts.iter().max().copied());
            }
            let order: Vec<(Timestamp, &Revision)> =
                summaries.iter().map(|s| (s.first_seen, &s.tally.revision)).collect();
            prop_assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{:?}", order);
            let total: u64 = summaries.iter().map(|s| s.tally.observed).sum();
            prop_assert_eq!(total, spans.len() as u64);
        }

        #[test]
        fn a_view_keeps_every_summary_and_places_every_replica_set_once(
            spans in timed_spans(),
            (replica_sets, shuffled) in replica_sets().prop_flat_map(|sets| (Just(sets.clone()), Just(sets).prop_shuffle())),
        ) {
            let summaries = RevisionSummary::from_spans(&spans);
            let view = ClusterView::join(summaries.to_vec(), &replica_sets);
            prop_assert_eq!(&ClusterView::join(summaries.clone(), &shuffled), &view);
            let kept: Vec<RevisionSummary> = view.revisions.iter().map(|r| r.summary.clone()).collect();
            prop_assert_eq!(&kept, &summaries);
            for revision in &view.revisions {
                let wanted = replica_sets
                    .iter()
                    .find(|r| r.revision == revision.summary.tally.revision)
                    .map(|r| r.replica_set);
                prop_assert_eq!(revision.replica_set, wanted);
            }
            let served: BTreeSet<&Revision> = summaries.iter().map(|s| &s.tally.revision).collect();
            let mut apart: Vec<ClusterRevision> = replica_sets
                .iter()
                .filter(|r| !served.contains(&r.revision))
                .cloned()
                .collect();
            apart.sort_by(|a, b| (a.replica_set.revision, &a.revision).cmp(&(b.replica_set.revision, &b.revision)));
            prop_assert_eq!(&view.without_spans, &apart);
        }
    }

    fn replica_sets() -> impl Strategy<Value = Vec<ClusterRevision>> {
        proptest::sample::subsequence(vec!["a", "b", "c", "d", "e", "f"], 0..=6).prop_flat_map(
            |hashes| {
                let count = hashes.len();
                (
                    Just(hashes),
                    proptest::collection::vec((1u64..4, any::<u32>(), any::<u32>()), count),
                )
                    .prop_map(|(hashes, states)| {
                        hashes
                            .into_iter()
                            .zip(states)
                            .map(
                                |(hash, (revision, replicas, ready_replicas))| ClusterRevision {
                                    revision: hash.parse().unwrap(),
                                    replica_set: ReplicaSetState {
                                        revision: NonZeroU64::new(revision).unwrap(),
                                        replicas,
                                        ready_replicas,
                                    },
                                },
                            )
                            .collect()
                    })
            },
        )
    }

    fn days_since_1970(year: i64, month: i64, day: i64) -> i64 {
        let days_in_year = |y: i64| (1..=12).map(|m| days_in_month(y, m)).sum::<i64>();
        let years: i64 = if year >= 1970 {
            (1970..year).map(days_in_year).sum()
        } else {
            -(year..1970).map(days_in_year).sum::<i64>()
        };
        years + (1..month).map(|m| days_in_month(year, m)).sum::<i64>() + day - 1
    }

    fn start_nanos() -> impl Strategy<Value = i64> {
        const DAY: i64 = 86_400_000_000_000;
        prop_oneof![
            any::<i64>(),
            -100_000_000_000_000_000i64..100_000_000_000_000_000,
            (-106_751i64..=106_751, -1i64..=1)
                .prop_map(|(day, offset)| (day * DAY).saturating_add(offset)),
            (
                prop_oneof![
                    1680i64..2260,
                    proptest::sample::select(vec![1700i64, 1800, 1900, 2000, 2100, 2200]),
                ],
                58i64..=60,
                -1i64..=1,
            )
                .prop_map(|(year, day_of_year, offset)| {
                    let between: i64 = (year.min(1970)..year.max(1970))
                        .map(|y| if is_leap(y) { 366 } else { 365 })
                        .sum();
                    let new_year = if year >= 1970 { between } else { -between };
                    (new_year + day_of_year) * DAY + offset
                }),
        ]
    }

    fn is_leap(year: i64) -> bool {
        year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
    }

    fn days_in_month(year: i64, month: i64) -> i64 {
        match month {
            2 if is_leap(year) => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        }
    }

    fn read_rfc_3339(text: &str) -> Option<i128> {
        let bytes = text.as_bytes();
        if bytes.len() != 30 {
            return None;
        }
        let separators = [
            (4, b'-'),
            (7, b'-'),
            (10, b'T'),
            (13, b':'),
            (16, b':'),
            (19, b'.'),
            (29, b'Z'),
        ];
        if separators.iter().any(|&(at, want)| bytes[at] != want) {
            return None;
        }
        let number = |from: usize, to: usize| -> Option<i64> {
            let part = &text[from..to];
            if part.bytes().all(|b| b.is_ascii_digit()) {
                part.parse().ok()
            } else {
                None
            }
        };
        let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
        let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
        let nanos = number(20, 29)?;
        let valid = (1..=12).contains(&month)
            && (1..=days_in_month(year, month)).contains(&day)
            && hour < 24
            && minute < 60
            && second < 60;
        if !valid {
            return None;
        }
        let mut days = 0i64;
        for y in year.min(1970)..year.max(1970) {
            let length = if is_leap(y) { 366 } else { 365 };
            days += if year >= 1970 { length } else { -length };
        }
        days += (1..month).map(|m| days_in_month(year, m)).sum::<i64>() + day - 1;
        let seconds = i128::from(days) * 86_400 + i128::from(hour * 3600 + minute * 60 + second);
        Some(seconds * 1_000_000_000 + i128::from(nanos))
    }

    fn timed_spans() -> impl Strategy<Value = Vec<TimedSpan>> {
        let start = prop_oneof![-4i64..4, any::<i64>()];
        proptest::collection::vec((0u8..4, 100u16..600, start), 0..40).prop_map(|spans| {
            let revisions = ["d", "c", "b", "a"].map(|r| r.parse::<Revision>().unwrap());
            spans
                .into_iter()
                .enumerate()
                .map(|(i, (revision, http_status, start))| TimedSpan {
                    span: ServerSpan {
                        trace_id: format!("{i:032x}").parse().unwrap(),
                        span_id: format!("{i:016x}").parse().unwrap(),
                        revision: revisions[usize::from(revision)].clone(),
                        http_status: HttpStatus::try_from(http_status).unwrap(),
                        duration_ns: None,
                    },
                    start_time: Timestamp::from_unix_nanos(start),
                })
                .collect()
        })
    }
}
