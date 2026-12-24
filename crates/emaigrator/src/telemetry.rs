//! The one log pipeline, the page of the counters and the export of traces. The log goes to standard
//! error. Nothing else leaves the process until a setting asks for it (R-40).

use std::panic::Location;

use emaigrator_core::TelemetrySettings;
use metrics_exporter_prometheus::PrometheusBuilder;
use opentelemetry::trace::TracerProvider;
use opentelemetry_otlp::{SpanExporter, WithExportConfig};
use opentelemetry_sdk::{
    Resource,
    trace::{Sampler, SdkTracerProvider},
};
use tracing::{Subscriber, level_filters::LevelFilter};
use tracing_subscriber::{
    Layer, Registry,
    filter::{Targets, filter_fn},
    fmt::{self, MakeWriter},
    layer::SubscriberExt,
    registry::LookupSpan,
    util::SubscriberInitExt,
};
use url::Url;

/// Dropping it sends the last spans.
pub struct Telemetry(Option<SdkTracerProvider>);

impl Drop for Telemetry {
    fn drop(&mut self) {
        if let Some(traces) = &self.0 {
            // The library logs why a send failed.
            let _ = traces.shutdown();
        }
    }
}

/// Sets the one global subscriber (standard error), the panic hook, the trace export when
/// `otlp_endpoint` is set, the metrics page when `metrics_listen` is set.
///
/// # Errors
/// Names the setting that cannot be used, never its value.
pub fn init(settings: &TelemetrySettings, verbose: bool) -> Result<Telemetry, String> {
    let endpoint = settings.otlp_endpoint.as_deref();
    let traces = endpoint.filter(|at| !at.is_empty()).map(traces);
    let traces = traces.transpose()?;
    // Before the globals: a port that is taken leaves nothing set.
    if let Some(address) = settings.metrics_listen {
        let page = PrometheusBuilder::new().with_http_listener(address);
        page.install()
            .map_err(|error| format!("telemetry.metrics_listen: {error}"))?;
    }
    // Spans only: the lines of the log are not traces.
    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "the method is not general enough over the lifetime of the metadata"
    )]
    let spans = traces.as_ref().map(|traces| {
        tracing_opentelemetry::layer()
            .with_tracer(traces.tracer("emaigrator"))
            .with_filter(filter_fn(|found| found.is_span()))
    });
    let all = logs(settings, verbose, std::io::stderr).with(spans);
    all.try_init()
        .map_err(|_| "telemetry: a log subscriber is set already".to_owned())?;
    // The hook of Rust prints the text of a panic, and that may hold a piece of a message.
    // A panic inside a library names only the file of the library.
    std::panic::set_hook(Box::new(|panic| {
        let at = panic.location();
        let (file, line) = (at.map(Location::file), at.map(Location::line));
        tracing::error!(file, line, "a panic");
    }));
    Ok(Telemetry(traces))
}

/// The log part of `init`, for tests.
pub fn subscriber<W>(
    settings: &TelemetrySettings,
    verbose: bool,
    writer: W,
) -> impl Subscriber + Send + Sync
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    logs(settings, verbose, writer)
}

fn logs<W>(
    settings: &TelemetrySettings,
    verbose: bool,
    writer: W,
) -> impl Subscriber + for<'s> LookupSpan<'s> + Send + Sync
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let ours = if verbose {
        LevelFilter::DEBUG
    } else {
        LevelFilter::INFO
    };
    // The prefix covers every crate of ours.
    let filter = Targets::new()
        .with_default(LevelFilter::WARN)
        .with_target("emaigrator", ours);
    let lines = fmt::layer().with_writer(writer);
    let lines = if settings.json_logs {
        lines.json().boxed()
    } else {
        lines.boxed()
    };
    Registry::default().with(filter).with(lines)
}

fn traces(endpoint: &str) -> Result<SdkTracerProvider, String> {
    let bad = || "telemetry.otlp_endpoint: is not an address such as http://host:4318".to_owned();
    let address = Url::parse(endpoint).map_err(|_| bad())?;
    let refused = !matches!(address.scheme(), "http" | "https")
        // The library sends no `Authorization` header for them.
        || !address.username().is_empty()
        || address.password().is_some()
        || address.query().is_some()
        || address.fragment().is_some()
        || address.path().trim_end_matches('/').ends_with("/v1/traces");
    if refused {
        return Err(bad());
    }
    // The library adds this path only to an address that it read from the environment itself.
    let url = format!("{}/v1/traces", address.as_str().trim_end_matches('/'));
    let exporter = SpanExporter::builder().with_http().with_endpoint(url);
    let exporter = exporter.build().map_err(|_| bad())?;
    // Empty, not the default one: that one reads `OTEL_` variables (R-40).
    let resource = Resource::builder_empty().with_service_name("emaigrator");
    Ok(SdkTracerProvider::builder()
        // Said here, or `OTEL_TRACES_SAMPLER` could switch the export off without a sign.
        .with_sampler(Sampler::AlwaysOn)
        .with_batch_exporter(exporter)
        .with_resource(resource.build())
        .build())
}
