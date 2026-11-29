//! The spans of one trace, bounded for an agent to read.
//!
//! Span names, services, status messages, and exceptions are text that the app under test
//! wrote. This module bounds the number of spans and exceptions and the length of each text,
//! and replaces the characters that could hide or restructure text.

use crate::domain::{HttpStatus, Revision, SpanId, StartTime, TraceId};

/// The most spans that a view keeps.
pub const MAX_SPANS: usize = 64;
/// The most exceptions that a view keeps per span.
pub const MAX_EXCEPTIONS: usize = 4;
/// The most UTF-8 bytes of a span name, a service name, or an exception type.
pub const NAME_LIMIT: usize = 256;
/// The most UTF-8 bytes of a status message or an exception message.
pub const MESSAGE_LIMIT: usize = 1024;

/// The OpenTelemetry span kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanKind {
    Unspecified,
    Internal,
    Server,
    Client,
    Producer,
    Consumer,
}

/// The OpenTelemetry span status code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanStatus {
    Unset,
    Ok,
    Error,
}

/// An `exception` event of a span: its `exception.type` and `exception.message` attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exception {
    pub type_name: Option<String>,
    pub message: Option<String>,
}

/// One span of a trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceSpan {
    pub trace_id: TraceId,
    pub span_id: SpanId,
    pub parent_span_id: Option<SpanId>,
    pub name: String,
    pub kind: SpanKind,
    pub service: Option<String>,
    pub start_time: StartTime,
    pub duration_ns: u64,
    pub status: SpanStatus,
    pub status_message: Option<String>,
    pub http_status: Option<HttpStatus>,
    pub revision: Option<Revision>,
    pub exceptions: Vec<Exception>,
}

impl TraceSpan {
    /// A span explains a failure when its status is `Error`, it recorded an exception, or it
    /// answered with an HTTP 5xx status.
    pub fn is_failure(&self) -> bool {
        self.status == SpanStatus::Error
            || !self.exceptions.is_empty()
            || self
                .http_status
                .is_some_and(|status| (500..=599).contains(&status.code()))
    }

    fn bounded(self, truncated: &mut bool) -> Self {
        let mut text = |value: &str, limit: usize| {
            let (kept, cut) = bound_text(value, limit);
            *truncated |= cut;
            kept
        };
        let name = text(&self.name, NAME_LIMIT);
        let service = self.service.as_deref().map(|s| text(s, NAME_LIMIT));
        let status_message = self
            .status_message
            .as_deref()
            .map(|s| text(s, MESSAGE_LIMIT));
        let exceptions = self
            .exceptions
            .iter()
            .take(MAX_EXCEPTIONS)
            .map(|exception| Exception {
                type_name: exception.type_name.as_deref().map(|s| text(s, NAME_LIMIT)),
                message: exception.message.as_deref().map(|s| text(s, MESSAGE_LIMIT)),
            })
            .collect();
        *truncated |= self.exceptions.len() > MAX_EXCEPTIONS;
        Self {
            name,
            service,
            status_message,
            exceptions,
            ..self
        }
    }
}

/// The bounded spans of one trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceView {
    pub trace_id: TraceId,
    /// The distinct spans of the trace, before the bound.
    pub span_count: usize,
    /// True when the view left out a span or an exception, or cut a text.
    pub truncated: bool,
    /// At most `MAX_SPANS` spans, ordered by start time and then by span ID.
    pub spans: Vec<TraceSpan>,
}

impl TraceView {
    /// Bounds the distinct spans of one trace. When the trace has more than `MAX_SPANS` spans,
    /// the spans that explain a failure are kept first, the earliest first, and the rest fill
    /// the view the earliest first.
    pub fn from_spans(trace_id: TraceId, mut spans: Vec<TraceSpan>) -> Self {
        let span_count = spans.len();
        let mut truncated = span_count > MAX_SPANS;
        spans.sort_by(|a, b| (a.start_time, &a.span_id).cmp(&(b.start_time, &b.span_id)));
        if truncated {
            spans.sort_by_key(|span| !span.is_failure());
            spans.truncate(MAX_SPANS);
            spans.sort_by(|a, b| (a.start_time, &a.span_id).cmp(&(b.start_time, &b.span_id)));
        }
        let spans = spans
            .into_iter()
            .map(|span| span.bounded(&mut truncated))
            .collect();
        Self {
            trace_id,
            span_count,
            truncated,
            spans,
        }
    }
}

/// Replaces each control character, bidirectional formatting character, and line or
/// paragraph separator with U+FFFD, then keeps the longest prefix of at most `limit` UTF-8
/// bytes. The flag is true when the prefix is shorter than the text.
pub fn bound_text(text: &str, limit: usize) -> (String, bool) {
    let mut kept = String::with_capacity(text.len().min(limit));
    for c in text.chars() {
        let shown = if is_hidden(c) {
            char::REPLACEMENT_CHARACTER
        } else {
            c
        };
        if kept.len() + shown.len_utf8() > limit {
            return (kept, true);
        }
        kept.push(shown);
    }
    (kept, false)
}

/// Replaces each control character, bidirectional formatting character, and line or
/// paragraph separator with U+FFFD, the rule of `bound_text` without a limit.
pub fn clean(text: &str) -> String {
    text.chars()
        .map(|c| {
            if is_hidden(c) {
                char::REPLACEMENT_CHARACTER
            } else {
                c
            }
        })
        .collect()
}

/// A control character, a bidirectional formatting character, or a line or paragraph
/// separator. Each can make text read as a new line or in another order than it is stored.
fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
pub(crate) mod spans {
    use proptest::prelude::*;

    use super::*;

    pub fn span(index: u16, start: i64) -> TraceSpan {
        TraceSpan {
            trace_id: "0123456789abcdef0123456789abcdef".parse().unwrap(),
            span_id: format!("{index:016x}").parse().unwrap(),
            parent_span_id: None,
            name: format!("span {index}"),
            kind: SpanKind::Internal,
            service: Some("checkout".to_owned()),
            start_time: StartTime::from_unix_nanos(start),
            duration_ns: 1_000,
            status: SpanStatus::Unset,
            status_message: None,
            http_status: None,
            revision: None,
            exceptions: Vec::new(),
        }
    }

    fn text() -> impl Strategy<Value = String> {
        prop_oneof![
            8 => "[a-z \"\\\\\n\t\u{1}\u{202e}é😀]{0,12}",
            1 => any::<String>(),
            1 => ("[ -~é😀\n]{1,4}", 60usize..360).prop_map(|(part, count)| part.repeat(count)),
        ]
    }

    fn optional_text() -> impl Strategy<Value = Option<String>> {
        proptest::option::of(text())
    }

    fn kind() -> impl Strategy<Value = SpanKind> {
        prop_oneof![
            Just(SpanKind::Unspecified),
            Just(SpanKind::Internal),
            Just(SpanKind::Server),
            Just(SpanKind::Client),
            Just(SpanKind::Producer),
            Just(SpanKind::Consumer),
        ]
    }

    fn status() -> impl Strategy<Value = SpanStatus> {
        prop_oneof![
            Just(SpanStatus::Unset),
            Just(SpanStatus::Ok),
            Just(SpanStatus::Error),
        ]
    }

    fn exception() -> impl Strategy<Value = Exception> {
        (optional_text(), optional_text())
            .prop_map(|(type_name, message)| Exception { type_name, message })
    }

    /// Distinct spans of one trace with any text, kind, status, and exceptions.
    pub fn trace_spans(max: usize) -> impl Strategy<Value = Vec<TraceSpan>> {
        let one = (
            text(),
            kind(),
            optional_text(),
            prop_oneof![-3i64..3, any::<i64>()],
            any::<u64>(),
            status(),
            optional_text(),
            proptest::option::of(100u16..600),
            proptest::option::of("[A-Za-z0-9._-]{1,63}"),
            prop_oneof![
                3 => proptest::collection::vec(exception(), 0..2),
                1 => proptest::collection::vec(exception(), 0..7),
            ],
            proptest::option::of(any::<u16>()),
        );
        proptest::collection::vec(one, 0..max).prop_map(|spans| {
            spans
                .into_iter()
                .enumerate()
                .map(
                    |(
                        index,
                        (
                            name,
                            kind,
                            service,
                            start,
                            duration_ns,
                            status,
                            status_message,
                            http_status,
                            revision,
                            exceptions,
                            parent,
                        ),
                    )| TraceSpan {
                        parent_span_id: parent.map(|p| format!("{p:016x}").parse().unwrap()),
                        name,
                        kind,
                        service,
                        duration_ns,
                        status,
                        status_message,
                        http_status: http_status.map(|code| HttpStatus::try_from(code).unwrap()),
                        revision: revision.map(|r| r.parse().unwrap()),
                        exceptions,
                        ..span(index as u16, start)
                    },
                )
                .collect()
        })
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use super::spans::span;
    use super::*;

    pub(super) const HIDDEN: [char; 15] = [
        '\u{061c}', '\u{200e}', '\u{200f}', '\u{2028}', '\u{2029}', '\u{202a}', '\u{202b}',
        '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        '\u{85}',
    ];

    fn trace_id() -> TraceId {
        "0123456789abcdef0123456789abcdef".parse().unwrap()
    }

    fn failing(index: u16, start: i64) -> TraceSpan {
        TraceSpan {
            status: SpanStatus::Error,
            ..span(index, start)
        }
    }

    fn ids(view: &TraceView) -> Vec<String> {
        view.spans
            .iter()
            .map(|s| s.span_id.as_str().to_owned())
            .collect()
    }

    #[test]
    fn a_text_within_the_limit_is_kept() {
        assert_eq!(bound_text("abc", 3), ("abc".to_owned(), false));
        assert_eq!(bound_text("", 0), (String::new(), false));
        assert_eq!(bound_text("é", 2), ("é".to_owned(), false));
    }

    #[test]
    fn a_longer_text_is_cut_at_a_character_boundary() {
        assert_eq!(bound_text("abcd", 3), ("abc".to_owned(), true));
        assert_eq!(bound_text("é", 1), (String::new(), true));
        assert_eq!(bound_text("aé", 2), ("a".to_owned(), true));
        assert_eq!(bound_text("a😀b", 4), ("a".to_owned(), true));
        assert_eq!(bound_text("a😀b", 5), ("a😀".to_owned(), true));
    }

    #[test]
    fn control_bidirectional_and_separator_characters_become_u_fffd() {
        assert_eq!(
            bound_text("a\nb\r\tc\u{0}\u{1b}[31m\u{7f}", 100).0,
            "a\u{fffd}b\u{fffd}\u{fffd}c\u{fffd}\u{fffd}[31m\u{fffd}"
        );
        for c in HIDDEN {
            assert_eq!(
                bound_text(&format!("x{c}y"), 100),
                ("x\u{fffd}y".to_owned(), false),
                "{c:?}"
            );
        }
        assert_eq!(
            bound_text("\"quoted\" \\ é 😀 \u{200b}", 100).0,
            "\"quoted\" \\ é 😀 \u{200b}"
        );
    }

    #[test]
    fn a_replacement_counts_three_bytes_toward_the_limit() {
        assert_eq!(bound_text("a\n", 3), ("a".to_owned(), true));
        assert_eq!(bound_text("a\n", 4), ("a\u{fffd}".to_owned(), false));
    }

    #[test]
    fn a_span_explains_a_failure_by_its_status_an_exception_or_a_5xx() {
        assert!(!span(1, 0).is_failure());
        assert!(failing(1, 0).is_failure());
        let ok = TraceSpan {
            status: SpanStatus::Ok,
            ..span(1, 0)
        };
        assert!(!ok.is_failure());
        let thrown = TraceSpan {
            exceptions: vec![Exception {
                type_name: None,
                message: None,
            }],
            ..span(1, 0)
        };
        assert!(thrown.is_failure());
        for (code, failure) in [(200, false), (499, false), (500, true), (599, true)] {
            let answered = TraceSpan {
                http_status: Some(HttpStatus::try_from(code).unwrap()),
                ..span(1, 0)
            };
            assert_eq!(answered.is_failure(), failure, "{code}");
        }
    }

    #[test]
    fn spans_are_ordered_by_start_time_and_then_by_span_id() {
        let view = TraceView::from_spans(
            trace_id(),
            vec![span(3, 20), span(2, 10), span(1, 20), span(4, -5)],
        );
        assert_eq!(
            ids(&view),
            [
                "0000000000000004",
                "0000000000000002",
                "0000000000000001",
                "0000000000000003"
            ]
        );
        assert_eq!(view.span_count, 4);
        assert!(!view.truncated);
        assert_eq!(view.trace_id, trace_id());
    }

    #[test]
    fn a_trace_of_exactly_max_spans_is_whole() {
        let spans: Vec<TraceSpan> = (0..MAX_SPANS as u16).map(|i| span(i, i.into())).collect();
        let view = TraceView::from_spans(trace_id(), spans.clone());
        assert_eq!(view.spans, spans);
        assert_eq!(view.span_count, MAX_SPANS);
        assert!(!view.truncated);
    }

    #[test]
    fn a_longer_trace_keeps_the_failures_and_then_the_earliest_spans() {
        let mut spans: Vec<TraceSpan> = (0..100u16).map(|i| span(i, i.into())).collect();
        spans[90] = failing(90, 90);
        spans[99] = failing(99, 99);
        let view = TraceView::from_spans(trace_id(), spans);
        let mut want: Vec<String> = (0..62u16).map(|i| format!("{i:016x}")).collect();
        want.extend([format!("{:016x}", 90), format!("{:016x}", 99)]);
        assert_eq!(ids(&view), want);
        assert_eq!(view.span_count, 100);
        assert!(view.truncated);
    }

    #[test]
    fn more_failures_than_max_spans_keep_the_earliest_failures() {
        let spans: Vec<TraceSpan> = (0..70u16)
            .map(|i| {
                if i == 3 {
                    span(i, 3)
                } else {
                    failing(i, i.into())
                }
            })
            .collect();
        let view = TraceView::from_spans(trace_id(), spans);
        assert_eq!(view.spans.len(), MAX_SPANS);
        assert!(view.spans.iter().all(TraceSpan::is_failure));
        assert_eq!(
            view.spans.last().unwrap().span_id.as_str(),
            format!("{:016x}", 64)
        );
    }

    #[test]
    fn the_texts_of_a_span_are_bounded_and_more_exceptions_are_left_out() {
        let long = "x".repeat(MESSAGE_LIMIT + 1);
        let exception = Exception {
            type_name: Some("t".repeat(NAME_LIMIT + 1)),
            message: Some(long.clone()),
        };
        let wordy = TraceSpan {
            name: "n".repeat(NAME_LIMIT + 1),
            service: Some("s".repeat(NAME_LIMIT + 1)),
            status_message: Some(long),
            exceptions: vec![exception; MAX_EXCEPTIONS + 1],
            ..span(1, 0)
        };
        let view = TraceView::from_spans(trace_id(), vec![wordy]);
        let got = &view.spans[0];
        assert!(view.truncated);
        assert_eq!(got.name, "n".repeat(NAME_LIMIT));
        assert_eq!(got.service, Some("s".repeat(NAME_LIMIT)));
        assert_eq!(got.status_message, Some("x".repeat(MESSAGE_LIMIT)));
        assert_eq!(got.exceptions.len(), MAX_EXCEPTIONS);
        for exception in &got.exceptions {
            assert_eq!(exception.type_name, Some("t".repeat(NAME_LIMIT)));
            assert_eq!(exception.message, Some("x".repeat(MESSAGE_LIMIT)));
        }
    }

    #[test]
    fn each_cut_text_alone_marks_the_view_truncated() {
        let cases: [fn(&mut TraceSpan); 6] = [
            |s| s.name = "n".repeat(NAME_LIMIT + 1),
            |s| s.service = Some("s".repeat(NAME_LIMIT + 1)),
            |s| s.status_message = Some("m".repeat(MESSAGE_LIMIT + 1)),
            |s| {
                s.exceptions = vec![Exception {
                    type_name: Some("t".repeat(NAME_LIMIT + 1)),
                    message: None,
                }]
            },
            |s| {
                s.exceptions = vec![Exception {
                    type_name: None,
                    message: Some("m".repeat(MESSAGE_LIMIT + 1)),
                }]
            },
            |s| {
                s.exceptions = vec![
                    Exception {
                        type_name: None,
                        message: None
                    };
                    MAX_EXCEPTIONS + 1
                ]
            },
        ];
        for (index, change) in cases.into_iter().enumerate() {
            let mut one = span(1, 0);
            change(&mut one);
            let view = TraceView::from_spans(trace_id(), vec![span(0, 0), one]);
            assert!(view.truncated, "case {index}");
        }
        let whole = TraceSpan {
            name: "n".repeat(NAME_LIMIT),
            service: Some("s".repeat(NAME_LIMIT)),
            status_message: Some("m".repeat(MESSAGE_LIMIT)),
            exceptions: vec![
                Exception {
                    type_name: Some("t".repeat(NAME_LIMIT)),
                    message: Some("m".repeat(MESSAGE_LIMIT)),
                };
                MAX_EXCEPTIONS
            ],
            ..span(1, 0)
        };
        let view = TraceView::from_spans(trace_id(), vec![whole.clone()]);
        assert!(!view.truncated);
        assert_eq!(view.spans, vec![whole]);
    }

    #[test]
    fn no_spans_give_an_empty_view() {
        let view = TraceView::from_spans(trace_id(), Vec::new());
        assert_eq!(view.span_count, 0);
        assert!(view.spans.is_empty());
        assert!(!view.truncated);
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

    use super::spans::trace_spans;
    use super::tests::HIDDEN;
    use super::*;

    fn config() -> Config {
        Config {
            failure_persistence: None,
            ..Config::default()
        }
    }

    fn is_hidden(c: char) -> bool {
        c.is_control() || HIDDEN.contains(&c)
    }

    fn any_text() -> impl Strategy<Value = String> {
        proptest::collection::vec(
            prop_oneof![
                4 => any::<char>(),
                1 => proptest::sample::select(HIDDEN.to_vec()),
                1 => prop_oneof![0u8..0x20, Just(0x7f), 0x80u8..0xa0].prop_map(char::from),
            ],
            0..60,
        )
        .prop_map(String::from_iter)
    }

    fn shown(text: &str) -> String {
        text.chars()
            .map(|c| if is_hidden(c) { '\u{fffd}' } else { c })
            .collect()
    }

    fn texts(span: &TraceSpan) -> Vec<(&str, usize)> {
        let mut texts = vec![(span.name.as_str(), NAME_LIMIT)];
        texts.extend(span.service.as_deref().map(|s| (s, NAME_LIMIT)));
        texts.extend(span.status_message.as_deref().map(|s| (s, MESSAGE_LIMIT)));
        for exception in &span.exceptions {
            texts.extend(exception.type_name.as_deref().map(|s| (s, NAME_LIMIT)));
            texts.extend(exception.message.as_deref().map(|s| (s, MESSAGE_LIMIT)));
        }
        texts
    }

    fn bounded_like(got: Option<&str>, original: Option<&str>, limit: usize) -> bool {
        match (got, original) {
            (None, None) => true,
            (Some(got), Some(original)) => {
                let shown = shown(original);
                got.len() <= limit
                    && shown.starts_with(got)
                    && (got == shown || shown.len() > limit && got.len() + 4 > limit)
            }
            _ => false,
        }
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn a_bounded_text_is_the_longest_shown_prefix_within_the_limit(
            text in any_text(),
            limit in prop_oneof![0usize..80, 0usize..2000],
        ) {
            let (got, cut) = bound_text(&text, limit);
            let shown = shown(&text);
            prop_assert!(got.len() <= limit, "{} bytes over {}", got.len(), limit);
            prop_assert!(!got.chars().any(is_hidden), "{:?}", got);
            prop_assert!(shown.starts_with(&got), "{:?} is not a prefix of {:?}", got, shown);
            prop_assert_eq!(cut, shown.len() > limit);
            if cut {
                let next = shown[got.len()..].chars().next().unwrap();
                prop_assert!(got.len() + next.len_utf8() > limit);
            } else {
                prop_assert_eq!(&got, &shown);
            }
        }

        #[test]
        fn a_view_keeps_at_most_max_spans_in_order_and_counts_them_all(
            spans in trace_spans(90),
        ) {
            let view = TraceView::from_spans(spans.first().map_or_else(
                || "0123456789abcdef0123456789abcdef".parse().unwrap(),
                |s| s.trace_id.clone(),
            ), spans.clone());
            prop_assert_eq!(view.span_count, spans.len());
            prop_assert_eq!(view.spans.len(), spans.len().min(MAX_SPANS));
            let keys: Vec<(StartTime, &SpanId)> = view.spans.iter().map(|s| (s.start_time, &s.span_id)).collect();
            prop_assert!(keys.windows(2).all(|pair| pair[0] < pair[1]), "{:?}", keys);
            let kept: BTreeSet<&SpanId> = view.spans.iter().map(|s| &s.span_id).collect();
            let mut sorted: Vec<&TraceSpan> = spans.iter().collect();
            sorted.sort_by_key(|s| (s.start_time, &s.span_id));
            for failure in [true, false] {
                let group: Vec<bool> = sorted
                    .iter()
                    .filter(|s| s.is_failure() == failure)
                    .map(|s| kept.contains(&s.span_id))
                    .collect();
                prop_assert!(group.windows(2).all(|pair| pair[0] || !pair[1]), "a later span was kept over an earlier one");
            }
            let left_out_failure = sorted.iter().any(|s| s.is_failure() && !kept.contains(&s.span_id));
            if left_out_failure {
                prop_assert!(view.spans.iter().all(TraceSpan::is_failure), "a failure was left out for a span that did not fail");
            }
        }

        #[test]
        fn each_kept_span_is_its_original_with_bounded_text(spans in trace_spans(90)) {
            let view = TraceView::from_spans("0123456789abcdef0123456789abcdef".parse().unwrap(), spans.clone());
            let mut any_cut = spans.len() > MAX_SPANS;
            for got in &view.spans {
                let original = spans.iter().find(|s| s.span_id == got.span_id).unwrap();
                prop_assert_eq!(
                    (&got.trace_id, &got.parent_span_id, got.kind, got.start_time, got.duration_ns, got.status, got.http_status, &got.revision),
                    (&original.trace_id, &original.parent_span_id, original.kind, original.start_time, original.duration_ns, original.status, original.http_status, &original.revision)
                );
                prop_assert!(bounded_like(Some(&got.name), Some(&original.name), NAME_LIMIT));
                prop_assert!(bounded_like(got.service.as_deref(), original.service.as_deref(), NAME_LIMIT));
                prop_assert!(bounded_like(got.status_message.as_deref(), original.status_message.as_deref(), MESSAGE_LIMIT));
                prop_assert_eq!(got.exceptions.len(), original.exceptions.len().min(MAX_EXCEPTIONS));
                for (kept, exception) in got.exceptions.iter().zip(&original.exceptions) {
                    prop_assert!(bounded_like(kept.type_name.as_deref(), exception.type_name.as_deref(), NAME_LIMIT));
                    prop_assert!(bounded_like(kept.message.as_deref(), exception.message.as_deref(), MESSAGE_LIMIT));
                }
                prop_assert_eq!(got.is_failure(), original.is_failure());
                any_cut |= original.exceptions.len() > MAX_EXCEPTIONS
                    || texts(original).iter().any(|(text, limit)| shown(text).len() > *limit);
                for (text, limit) in texts(got) {
                    prop_assert!(text.len() <= limit && !text.chars().any(is_hidden), "{:?}", text);
                }
            }
            prop_assert_eq!(view.truncated, any_cut);
        }

        #[test]
        fn a_view_does_not_depend_on_the_order_of_the_spans(
            (spans, shuffled) in trace_spans(90).prop_flat_map(|spans| (Just(spans.clone()), Just(spans).prop_shuffle())),
        ) {
            let trace_id: TraceId = "0123456789abcdef0123456789abcdef".parse().unwrap();
            prop_assert_eq!(
                TraceView::from_spans(trace_id.clone(), shuffled),
                TraceView::from_spans(trace_id, spans)
            );
        }
    }
}
