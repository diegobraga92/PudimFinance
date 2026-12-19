//! HTTP API server binary.

use std::net::SocketAddr;
use std::time::Duration;

use axum::http::StatusCode;
use axum::Router;
use tokio::net::TcpListener;
use tokio::signal;
use tower_http::cors::CorsLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;
use tracing::info;
use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;

use backend::config::Config;
use backend::db::init_pool;
use backend::health::{health_handler, live_handler, ready_handler};
use backend::metrics::init_metrics_recorder;
use backend::openapi::ApiDoc;
use backend::routes::api_router;
use backend::state::AppState;

/// Entry point that validates config, initializes telemetry and the database,
/// then serves the HTTP API until shutdown.
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    let config = Config::from_env()?;

    backend::telemetry::init_logging(config.otel_endpoint.as_deref(), "pudimfinance-backend");
    info!(
        app_env = ?config.app_env,
        api_docs = config.enable_api_docs,
        metrics = config.metrics_enabled,
        events = config.events_enabled,
        registration = ?config.registration_mode,
        trust_proxy_headers = config.trust_proxy_headers,
        cors_origins = config.cors_allowed_origins.len(),
        "Loaded configuration"
    );

    let metrics_recorder = config.metrics_enabled.then(init_metrics_recorder);
    let pg_pool = init_pool(
        &config.database_url,
        config.database_pool_max_connections,
        config.database_pool_acquire_timeout_secs,
    )
    .await;
    let event_publisher = match config.rabbitmq_url.as_deref() {
        Some(url) => backend::events::EventPublisher::new(url),
        None => {
            info!("RabbitMQ event publishing disabled (EVENTS_ENABLED=false)");
            backend::events::EventPublisher::disabled()
        }
    };
    let google = if config.google_client_ids.is_empty() {
        info!("Google sign-in disabled (GOOGLE_CLIENT_IDS is empty)");
        None
    } else {
        info!(
            "Google sign-in enabled for {} client ID(s)",
            config.google_client_ids.len()
        );
        Some(std::sync::Arc::new(backend::google::GoogleVerifier::new(
            config.google_client_ids.clone(),
            config.google_client_secret.clone(),
            config.google_client_secret_client_id.clone(),
        )))
    };

    let app_state = AppState {
        pg_pool,
        event_publisher,
        jwt_secret: config.jwt_secret.clone(),
        rate_limiter: backend::middleware::RateLimiterState::new(),
        google,
        registration_mode: config.registration_mode,
        trust_proxy_headers: config.trust_proxy_headers,
    };

    let mut app = Router::new()
        .route("/health", axum::routing::get(health_handler))
        .route("/livez", axum::routing::get(live_handler))
        .route("/readyz", axum::routing::get(ready_handler))
        .merge(api_router());

    if let Some(recorder) = metrics_recorder {
        app = app.merge(backend::metrics::metrics_handler(recorder));
    } else {
        info!("Prometheus /metrics disabled (METRICS_ENABLED=false)");
    }

    let app = app
        .route_layer(axum::middleware::from_fn_with_state(
            app_state.clone(),
            backend::middleware::auth_middleware,
        ))
        // Runs before auth so /api/auth/login is rate-limited too.
        .layer(axum::middleware::from_fn_with_state(
            app_state.clone(),
            backend::middleware::rate_limit_middleware,
        ))
        // Deprecation headers (ADR 009) on legacy v1 endpoints.
        .layer(axum::middleware::from_fn(
            backend::middleware::deprecation_middleware,
        ))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(config.request_timeout_secs),
        ))
        .layer(TraceLayer::new_for_http())
        .layer(build_cors_layer(&config))
        .with_state(app_state);

    // Docs are merged after the auth/rate-limit layers (matching the previous
    // behaviour) and only exist when explicitly enabled.
    let app = if config.enable_api_docs {
        app.merge(SwaggerUi::new("/swagger-ui").url("/api-docs/openapi.json", ApiDoc::openapi()))
    } else {
        info!("API docs disabled (ENABLE_API_DOCS=false)");
        app
    };

    let addr: SocketAddr = config
        .server_addr()
        .parse()
        .expect("Invalid server address");
    info!("Starting server on {}", addr);

    let listener = TcpListener::bind(addr).await?;

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    info!("Server shutdown complete");
    Ok(())
}

/// Builds the CORS layer for the configured allowlist.
fn build_cors_layer(config: &Config) -> CorsLayer {
    backend::middleware::build_cors_layer(&config.cors_allowed_origins)
}

/// Waits for either Ctrl+C (SIGINT) or SIGTERM to trigger graceful shutdown.
async fn shutdown_signal() {
    let ctrl_c = async {
        signal::ctrl_c()
            .await
            .expect("Failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("Failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {
            info!("Received Ctrl+C, starting graceful shutdown");
        }
        _ = terminate => {
            info!("Received SIGTERM, starting graceful shutdown");
        }
    }

    // The OTel tracer provider flushes on drop at program exit.
    info!("Shutdown signal received, OpenTelemetry will flush on drop");
}
