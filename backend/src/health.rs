use axum::Json;
use serde::Serialize;
use tracing::info;
use utoipa::ToSchema;

use crate::db;
use crate::metrics;
use crate::state::AppState;

/// Successful health check payload returned with HTTP 200.
#[derive(Debug, Serialize, ToSchema)]
pub struct HealthResponse {
    /// Overall service status (e.g., `"ok"`).
    pub status: String,
    /// Database connection state (e.g., `"connected"`).
    pub database: String,
    /// RabbitMQ connection state (e.g., `"disabled"`).
    pub rabbitmq: String,
    /// Backend crate version from `CARGO_PKG_VERSION`.
    pub version: String,
}

/// Failed health check payload returned with HTTP 503.
#[derive(Debug, Serialize, ToSchema)]
pub struct HealthError {
    /// Overall service status (e.g., `"unhealthy"`).
    pub status: String,
    /// Database connection state (e.g., `"disconnected"`).
    pub database: String,
    /// RabbitMQ connection state (e.g., `"unknown"`).
    pub rabbitmq: String,
    /// Human-readable explanation of the failure.
    pub details: String,
}

/// Payload for the `/livez` liveness probe.
#[derive(Debug, Serialize, ToSchema)]
pub struct LivenessResponse {
    /// Always `"ok"` while the process can serve requests.
    pub status: String,
}

/// Payload for the `/readyz` readiness probe.
#[derive(Debug, Serialize, ToSchema)]
pub struct ReadinessResponse {
    /// `"ready"` when dependencies required for writes are reachable.
    pub status: String,
    /// PostgreSQL connection state (`"connected"` or `"disconnected"`).
    pub database: String,
}

/// Liveness probe: returns 200 without touching any dependency.
///
/// Suitable for container health checks and gateway upstream checks, which must
/// not fail just because PostgreSQL or RabbitMQ is briefly unavailable.
#[utoipa::path(
    get,
    path = "/livez",
    tag = "Health",
    responses(
        (status = 200, description = "Process is alive", body = LivenessResponse),
    ),
)]
pub async fn live_handler() -> Json<LivenessResponse> {
    Json(LivenessResponse {
        status: "ok".into(),
    })
}

/// Readiness probe: returns 200 when PostgreSQL is reachable, 503 otherwise.
///
/// RabbitMQ is optional and never affects readiness.
#[utoipa::path(
    get,
    path = "/readyz",
    tag = "Health",
    responses(
        (status = 200, description = "Service is ready", body = ReadinessResponse),
        (status = 503, description = "PostgreSQL is unreachable", body = ReadinessResponse),
    ),
)]
pub async fn ready_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> Result<Json<ReadinessResponse>, (axum::http::StatusCode, Json<ReadinessResponse>)> {
    if db::check_db_health(&state.pg_pool).await {
        Ok(Json(ReadinessResponse {
            status: "ready".into(),
            database: "connected".into(),
        }))
    } else {
        Err((
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(ReadinessResponse {
                status: "unavailable".into(),
                database: "disconnected".into(),
            }),
        ))
    }
}

/// Returns the health status of the backend and its dependencies
/// (PostgreSQL, RabbitMQ). Returns 200 if healthy, 503 if degraded.
///
/// RabbitMQ is optional: when event publishing is disabled the `rabbitmq` field
/// is `"disabled"`; when enabled but unreachable it is `"connecting"` and the
/// check still succeeds.
#[utoipa::path(
    get,
    path = "/health",
    tag = "Health",
    responses(
        (status = 200, description = "Service is healthy", body = HealthResponse),
        (status = 503, description = "Service is degraded or unavailable", body = HealthError),
    ),
)]
pub async fn health_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> Result<Json<HealthResponse>, (axum::http::StatusCode, Json<HealthError>)> {
    let db_healthy = db::check_db_health(&state.pg_pool).await;
    let events_enabled = state.event_publisher.is_enabled();
    let rabbitmq_healthy = if events_enabled {
        let healthy = state.event_publisher.is_healthy().await;
        metrics::set_rabbitmq_connected(healthy);
        healthy
    } else {
        false
    };
    let rabbitmq_status = |healthy: bool| {
        if !events_enabled {
            "disabled"
        } else if healthy {
            "connected"
        } else {
            "connecting"
        }
    };

    if !db_healthy {
        info!("Health check failed: database unreachable");
        return Err((
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(HealthError {
                status: "unhealthy".into(),
                database: "disconnected".into(),
                rabbitmq: if !events_enabled {
                    "disabled".into()
                } else if rabbitmq_healthy {
                    "connected".into()
                } else {
                    "unavailable".into()
                },
                details: "PostgreSQL connection failed".into(),
            }),
        ));
    }

    // RabbitMQ is optional, so report its state without failing the health check.
    Ok(Json(HealthResponse {
        status: "ok".into(),
        database: "connected".into(),
        rabbitmq: rabbitmq_status(rabbitmq_healthy).into(),
        version: env!("CARGO_PKG_VERSION").into(),
    }))
}

/// Documents the Prometheus `/metrics` endpoint for the OpenAPI spec.
///
/// Stub only. The live endpoint is served by the main router.
#[allow(dead_code)]
#[utoipa::path(
    get,
    path = "/metrics",
    tag = "Health",
    responses(
        (status = 200, description = "Prometheus metrics in text format", content_type = "text/plain"),
    ),
)]
pub fn metrics_handler_doc() -> &'static str {
    ""
}
