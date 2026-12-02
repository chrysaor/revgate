//! A sample checkout service for revgate.
//!
//! Every request becomes one OpenTelemetry SERVER span. The resource names the
//! namespace, the Deployment, and the `pod-template-hash` of the Pod, and the
//! span carries the run ID from the `x-revgate-run-id` request header. An injected
//! failure records an `exception` event and the status `Error`. Spans go to
//! `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` over OTLP/HTTP protobuf.

use std::env;
use std::error::Error;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use opentelemetry::propagation::{Extractor, TextMapPropagator};
use opentelemetry::trace::{Span, SpanKind, Status, Tracer, TracerProvider};
use opentelemetry::{Context, KeyValue};
use opentelemetry_otlp::{Protocol, SpanExporter, WithExportConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::{Sampler, SdkTracer, SdkTracerProvider};
use signal_hook::consts::signal::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use tiny_http::{Header, Request, Response, Server};

type BoxError = Box<dyn Error + Send + Sync>;

const RUN_ID_HEADER: &str = "x-revgate-run-id";
const REVISION_HEADER: &str = "x-revgate-revision";

/// The settings that the Pod passes through its environment.
struct Config {
    listen: String,
    fail_percent: u64,
    delay: Duration,
    revision: String,
    namespace: String,
    deployment: String,
}

fn required(name: &str) -> Result<String, BoxError> {
    match env::var(name) {
        Ok(value) if !value.is_empty() => Ok(value),
        _ => Err(format!("{name} must be set").into()),
    }
}

fn parse_fail_percent(value: &str) -> Result<u64, BoxError> {
    match value.parse::<u64>() {
        Ok(percent) if percent <= 100 => Ok(percent),
        _ => Err(format!("FAIL_PERCENT must be an integer from 0 to 100, got {value:?}").into()),
    }
}

fn parse_delay_ms(value: &str) -> Result<Duration, BoxError> {
    match value.parse::<u64>() {
        Ok(ms) if ms <= 10_000 => Ok(Duration::from_millis(ms)),
        _ => Err(format!("DELAY_MS must be an integer from 0 to 10000, got {value:?}").into()),
    }
}

impl Config {
    fn from_env() -> Result<Self, BoxError> {
        Ok(Self {
            listen: env::var("LISTEN_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".to_owned()),
            fail_percent: match env::var("FAIL_PERCENT") {
                Ok(value) => parse_fail_percent(&value)?,
                Err(_) => 0,
            },
            delay: match env::var("DELAY_MS") {
                Ok(value) => parse_delay_ms(&value)?,
                Err(_) => Duration::ZERO,
            },
            revision: required("POD_TEMPLATE_HASH")?,
            namespace: required("K8S_NAMESPACE")?,
            deployment: required("K8S_DEPLOYMENT_NAME")?,
        })
    }
}

/// A route that the app serves, as it appears in `http.route`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Checkout,
    Healthz,
}

impl Route {
    fn parse(path: &str) -> Option<Self> {
        match path {
            "/checkout" => Some(Self::Checkout),
            "/healthz" => Some(Self::Healthz),
            _ => None,
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::Checkout => "/checkout",
            Self::Healthz => "/healthz",
        }
    }
}

fn request_index(query: Option<&str>) -> Option<u64> {
    query?
        .split('&')
        .find_map(|pair| pair.strip_prefix("i="))
        .and_then(|value| value.parse().ok())
}

/// The HTTP status of a request. `GET /checkout?i=<n>` fails with 500 when
/// `n % 100 < fail_percent`, so any 100 consecutive indexes hold exactly
/// `fail_percent` failures, whichever Pod serves them.
fn status(method: &str, route: Option<Route>, query: Option<&str>, fail_percent: u64) -> u16 {
    match (method, route) {
        (_, None) => 404,
        ("GET", Some(Route::Healthz)) => 200,
        ("GET", Some(Route::Checkout)) => match request_index(query) {
            None => 400,
            Some(i) if i % 100 < fail_percent => 500,
            Some(_) => 200,
        },
        (_, Some(_)) => 405,
    }
}

/// How long a request on `route` waits inside its span before the response: `delay` for
/// `/checkout`, so a slow revision shows in the duration of its spans, and none for the probe.
fn wait(route: Option<Route>, delay: Duration) -> Duration {
    match route {
        Some(Route::Checkout) => delay,
        _ => Duration::ZERO,
    }
}

/// The `exception.type` of the exception event that an injected failure records.
const EXCEPTION_TYPE: &str = "InjectedFailure";

/// The `exception.message` of the exception event that an injected failure records, or
/// `None` when the request did not fail on purpose. The message names the request index, so
/// a reader of the trace can tell which request it was.
fn exception_message(status: u16, query: Option<&str>, fail_percent: u64) -> Option<String> {
    match (status, request_index(query)) {
        (500, Some(index)) => Some(format!(
            "injected failure for request {index}: FAIL_PERCENT is {fail_percent}"
        )),
        _ => None,
    }
}

/// The SERVER span name that the HTTP span conventions define: `{method} {route}`,
/// or `{method}` when no route matched.
fn span_name(method: &str, route: Option<Route>) -> String {
    match route {
        Some(route) => format!("{method} {}", route.path()),
        None => method.to_owned(),
    }
}

struct HeaderExtractor<'a>(&'a [Header]);

impl Extractor for HeaderExtractor<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|header| header.field.as_str().as_str().eq_ignore_ascii_case(key))
            .map(|header| header.value.as_str())
    }

    fn keys(&self) -> Vec<&str> {
        self.0
            .iter()
            .map(|header| header.field.as_str().as_str())
            .collect()
    }
}

struct App {
    config: Config,
    tracer: SdkTracer,
    propagator: TraceContextPropagator,
    revision_header: Header,
}

impl App {
    fn handle(&self, request: Request) {
        let method = request.method().as_str().to_owned();
        let (path, query) = match request.url().split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (request.url(), None),
        };
        let route = Route::parse(path);
        let status = status(&method, route, query, self.config.fail_percent);
        let exception = exception_message(status, query, self.config.fail_percent);

        let headers = HeaderExtractor(request.headers());
        let parent: Context = self.propagator.extract(&headers);
        let mut attributes = vec![KeyValue::new("http.request.method", method.clone())];
        if let Some(route) = route {
            attributes.push(KeyValue::new("http.route", route.path()));
        }
        if let Some(run_id) = headers.get(RUN_ID_HEADER) {
            attributes.push(KeyValue::new("revgate.run_id", run_id.to_owned()));
        }
        let mut span = self
            .tracer
            .span_builder(span_name(&method, route))
            .with_kind(SpanKind::Server)
            .with_attributes(attributes)
            .start_with_context(&self.tracer, &parent);

        thread::sleep(wait(route, self.config.delay));
        let response = Response::from_string(format!("{status}\n"))
            .with_status_code(status)
            .with_header(self.revision_header.clone());
        if let Err(error) = request.respond(response) {
            eprintln!("checkout: writing the response failed: {error}");
        }
        span.set_attribute(KeyValue::new(
            "http.response.status_code",
            i64::from(status),
        ));
        if let Some(message) = exception {
            span.add_event(
                "exception",
                vec![
                    KeyValue::new("exception.type", EXCEPTION_TYPE),
                    KeyValue::new("exception.message", message),
                ],
            );
            span.set_status(Status::error("injected failure"));
        }
        span.end();
    }
}

fn run() -> Result<(), BoxError> {
    let config = Config::from_env()?;
    let exporter = SpanExporter::builder()
        .with_http()
        .with_protocol(Protocol::HttpBinary)
        .build()?;
    let resource = Resource::builder_empty()
        .with_attributes([
            KeyValue::new("service.name", "checkout"),
            KeyValue::new("service.version", env!("CARGO_PKG_VERSION")),
            KeyValue::new("k8s.namespace.name", config.namespace.clone()),
            KeyValue::new("k8s.deployment.name", config.deployment.clone()),
            KeyValue::new("k8s.pod.label.pod-template-hash", config.revision.clone()),
        ])
        .build();
    let provider = SdkTracerProvider::builder()
        .with_sampler(Sampler::AlwaysOn)
        .with_resource(resource)
        .with_batch_exporter(exporter)
        .build();
    let revision_header = Header::from_bytes(REVISION_HEADER, config.revision.as_bytes())
        .map_err(|()| "POD_TEMPLATE_HASH is not a valid header value")?;

    let server = Arc::new(Server::http(&config.listen)?);
    let mut signals = Signals::new([SIGTERM, SIGINT])?;
    let stopper = Arc::clone(&server);
    let stop_requested = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop_requested);
    thread::spawn(move || {
        if signals.forever().next().is_some() {
            stop_flag.store(true, Ordering::SeqCst);
            stopper.unblock();
        }
    });
    eprintln!(
        "checkout {}: revision {} fails {}% of /checkout, waits {} ms on it, listens on {}",
        env!("CARGO_PKG_VERSION"),
        config.revision,
        config.fail_percent,
        config.delay.as_millis(),
        config.listen
    );

    let app = App {
        tracer: provider.tracer("checkout"),
        config,
        propagator: TraceContextPropagator::new(),
        revision_header,
    };
    for request in server.incoming_requests() {
        app.handle(request);
    }
    provider.shutdown()?;
    if !stop_requested.load(Ordering::SeqCst) {
        return Err("the server stopped accepting requests without a stop signal".into());
    }
    eprintln!("checkout: stopped after flushing every span");
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("checkout: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delay_is_whole_milliseconds_up_to_ten_seconds() {
        assert_eq!(parse_delay_ms("0").ok(), Some(Duration::ZERO));
        assert_eq!(parse_delay_ms("50").ok(), Some(Duration::from_millis(50)));
        assert_eq!(parse_delay_ms("10000").ok(), Some(Duration::from_secs(10)));
        for bad in ["10001", "-1", "1.5", ""] {
            assert_eq!(
                parse_delay_ms(bad).err().map(|error| error.to_string()),
                Some(format!(
                    "DELAY_MS must be an integer from 0 to 10000, got {bad:?}"
                ))
            );
        }
    }

    #[test]
    fn only_checkout_waits_for_the_delay() {
        let delay = Duration::from_millis(50);
        assert_eq!(wait(Some(Route::Checkout), delay), delay);
        assert_eq!(wait(Some(Route::Healthz), delay), Duration::ZERO);
        assert_eq!(wait(None, delay), Duration::ZERO);
    }

    #[test]
    fn exactly_fail_percent_of_any_hundred_indexes_fail() {
        for fail_percent in [0, 10, 100] {
            for start in [0, 37, 1000] {
                let failures = (start..start + 100)
                    .filter(|i| {
                        let query = format!("i={i}");
                        status("GET", Some(Route::Checkout), Some(&query), fail_percent) == 500
                    })
                    .count();
                assert_eq!(failures as u64, fail_percent);
            }
        }
    }

    #[test]
    fn checkout_without_an_index_is_a_bad_request() {
        assert_eq!(status("GET", Some(Route::Checkout), None, 10), 400);
        assert_eq!(status("GET", Some(Route::Checkout), Some("i=x"), 10), 400);
    }

    #[test]
    fn health_and_unknown_paths_never_fail_on_purpose() {
        assert_eq!(status("GET", Some(Route::Healthz), None, 100), 200);
        assert_eq!(status("GET", None, None, 100), 404);
        assert_eq!(status("POST", Some(Route::Checkout), Some("i=1"), 0), 405);
    }

    #[test]
    fn span_names_follow_the_http_conventions() {
        assert_eq!(span_name("GET", Some(Route::Checkout)), "GET /checkout");
        assert_eq!(span_name("GET", None), "GET");
    }

    #[test]
    fn an_injected_failure_names_its_request_and_nothing_else_fails_with_an_exception() {
        let failure = |query: &str, fail_percent| {
            let status = status("GET", Some(Route::Checkout), Some(query), fail_percent);
            exception_message(status, Some(query), fail_percent)
        };
        assert_eq!(
            failure("i=1042", 50).as_deref(),
            Some("injected failure for request 1042: FAIL_PERCENT is 50")
        );
        assert_eq!(failure("i=1050", 50), None);
        assert_eq!(exception_message(400, None, 50), None);
        assert_eq!(exception_message(404, Some("i=1"), 100), None);
    }

    #[test]
    fn fail_percent_accepts_zero_to_one_hundred() {
        assert_eq!(parse_fail_percent("10").ok(), Some(10));
        assert!(parse_fail_percent("101").is_err());
        assert!(parse_fail_percent("-1").is_err());
    }
}
