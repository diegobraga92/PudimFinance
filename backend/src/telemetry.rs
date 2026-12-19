use opentelemetry::trace::TracerProvider;
use opentelemetry::KeyValue;
use opentelemetry_otlp::SpanExporter;
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_sdk::trace::SdkTracerProvider;
use opentelemetry_sdk::Resource;
use tracing_subscriber::prelude::*;
use tracing_subscriber::EnvFilter;

/// Initializes structured JSON logging and, when an endpoint is configured,
/// OpenTelemetry tracing.
///
/// Filters verbosity via the `RUST_LOG` environment variable. When
/// `otel_endpoint` is `None` (or blank) no OTLP exporter is created, so the
/// backend does not repeatedly try to reach a collector that is not deployed.
pub fn init_logging(otel_endpoint: Option<&str>, service_name: &str) {
    match otel_endpoint
        .map(str::trim)
        .filter(|endpoint| !endpoint.is_empty())
    {
        Some(endpoint) => {
            let exporter = SpanExporter::builder()
                .with_tonic()
                .with_endpoint(endpoint)
                .build()
                .expect("Failed to create OTLP span exporter");

            let tracer_provider = SdkTracerProvider::builder()
                .with_resource(
                    Resource::builder()
                        .with_attributes([
                            KeyValue::new("service.name", service_name.to_string()),
                            KeyValue::new("service.version", env!("CARGO_PKG_VERSION").to_string()),
                        ])
                        .build(),
                )
                .with_batch_exporter(exporter)
                .build();

            let tracer = tracer_provider.tracer("pudimfinance-backend");
            opentelemetry::global::set_tracer_provider(tracer_provider);
            let telemetry_layer = tracing_opentelemetry::layer().with_tracer(tracer);
            let stdout_layer = tracing_subscriber::fmt::layer()
                .json()
                .with_target(true)
                .with_current_span(true)
                .with_span_list(true);

            tracing_subscriber::registry()
                .with(EnvFilter::from_default_env())
                .with(telemetry_layer)
                .with(stdout_layer)
                .init();

            tracing::info!("Logging and tracing initialized");
        }
        None => {
            let stdout_layer = tracing_subscriber::fmt::layer()
                .json()
                .with_target(true)
                .with_current_span(true)
                .with_span_list(true);

            tracing_subscriber::registry()
                .with(EnvFilter::from_default_env())
                .with(stdout_layer)
                .init();

            tracing::info!("Logging initialized (OpenTelemetry disabled)");
        }
    }
}
