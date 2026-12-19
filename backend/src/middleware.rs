//! Auth middleware that verifies the JWT on protected routes and injects claims.

#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use tokio::sync::RwLock;
use tower_http::cors::{AllowOrigin, CorsLayer};

use crate::auth;
use crate::state::AppState;

/// Paths served without a Bearer token. Exact matches only, so a new auth
/// route cannot accidentally become public through a prefix match.
pub const PUBLIC_PATHS: &[&str] = &[
    "/health",
    "/livez",
    "/readyz",
    "/metrics",
    "/api/auth/login",
    "/api/auth/register",
    "/api/auth/refresh",
    "/api/auth/google",
    "/api/auth/providers",
];

/// Maximum number of distinct rate-limit keys tracked per process.
pub const RATE_LIMIT_MAX_KEYS: usize = 10_000;

/// Returns whether `path` is explicitly public (no Bearer token required).
pub fn is_public_path(path: &str) -> bool {
    PUBLIC_PATHS.contains(&path)
}

/// A single fixed-window counter bucket.
#[derive(Debug, Clone, Copy)]
struct Window {
    start_secs: u64,
    count: u32,
    window_secs: u64,
}

/// Bounded fixed-window rate limiter state.
///
/// The map is capped at [`Self::max_keys`] entries; expired buckets are pruned
/// and, when still full, the oldest bucket is evicted so an attacker cannot
/// grow memory without bound or lock out other clients.
pub struct RateLimiter {
    windows: RwLock<HashMap<String, Window>>,
    max_keys: usize,
}

impl RateLimiter {
    /// Creates a rate limiter capped at [`RATE_LIMIT_MAX_KEYS`] keys.
    pub fn new() -> Self {
        Self::with_max_keys(RATE_LIMIT_MAX_KEYS)
    }

    /// Creates a rate limiter capped at `max_keys` distinct keys (at least 1).
    pub fn with_max_keys(max_keys: usize) -> Self {
        Self {
            windows: RwLock::new(HashMap::new()),
            max_keys: max_keys.max(1),
        }
    }

    /// Checks and records a request for `key`.
    ///
    /// Returns `Ok(())` when the request is allowed, or `Err(retry_after_secs)`
    /// when `limit` requests were already made in the current window.
    pub async fn check(&self, key: &str, limit: u32, window_secs: u64) -> Result<(), u64> {
        self.check_at(key, limit, window_secs, now_epoch_secs())
            .await
    }

    /// Same as [`Self::check`] with an explicit timestamp, for tests.
    async fn check_at(&self, key: &str, limit: u32, window_secs: u64, now: u64) -> Result<(), u64> {
        let mut windows = self.windows.write().await;

        if !windows.contains_key(key) && windows.len() >= self.max_keys {
            windows.retain(|_, window| now.saturating_sub(window.start_secs) < window.window_secs);
            while windows.len() >= self.max_keys {
                let oldest = windows
                    .iter()
                    .min_by_key(|(_, window)| window.start_secs)
                    .map(|(oldest_key, _)| oldest_key.clone());
                match oldest {
                    Some(oldest_key) => {
                        windows.remove(&oldest_key);
                    }
                    None => break,
                }
            }
        }

        let window_secs = window_secs.max(1);
        let entry = windows.entry(key.to_string()).or_insert(Window {
            start_secs: now,
            count: 0,
            window_secs,
        });

        if now.saturating_sub(entry.start_secs) >= entry.window_secs {
            *entry = Window {
                start_secs: now,
                count: 0,
                window_secs,
            };
        }

        if entry.count >= limit {
            let elapsed = now.saturating_sub(entry.start_secs);
            return Err(entry.window_secs.saturating_sub(elapsed).max(1));
        }

        entry.count += 1;
        Ok(())
    }

    /// Number of tracked buckets (test helper).
    #[cfg(test)]
    async fn len(&self) -> usize {
        self.windows.read().await.len()
    }
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

/// Shared rate limiter stored in app state for use by middleware.
#[derive(Clone, Default)]
pub struct RateLimiterState {
    inner: Arc<RateLimiter>,
}

impl RateLimiterState {
    /// Creates shared state wrapping a rate limiter.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RateLimiter::new()),
        }
    }

    /// Delegates to the underlying limiter.
    pub async fn check(&self, key: &str, limit: u32, window_secs: u64) -> Result<(), u64> {
        self.inner.check(key, limit, window_secs).await
    }
}

/// Returns the current time as epoch seconds.
fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Resolves the client IP used to key rate limits.
///
/// Forwarded headers are only honored when `trust_proxy_headers` is set. The
/// right-most `X-Forwarded-For` entry is the one appended by the trusted
/// gateway; entries to its left can be supplied by the client and are ignored.
/// Without the flag the TCP peer address is used, so a client cannot pick its
/// own rate-limit bucket by sending headers.
pub fn resolve_client_ip(
    headers: &HeaderMap,
    peer: Option<IpAddr>,
    trust_proxy_headers: bool,
) -> String {
    if trust_proxy_headers {
        if let Some(ip) = headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.rsplit(',').next())
            .and_then(|candidate| candidate.trim().parse::<IpAddr>().ok())
        {
            return ip.to_string();
        }
        if let Some(ip) = headers
            .get("x-real-ip")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<IpAddr>().ok())
        {
            return ip.to_string();
        }
    }
    peer.map(|ip| ip.to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Builds the CORS layer from the validated origin allowlist.
///
/// Credentials are not allowed because tokens travel in the `Authorization`
/// header; origins not on the list receive no CORS headers at all.
pub fn build_cors_layer(allowed_origins: &[String]) -> CorsLayer {
    let origins: Vec<HeaderValue> = allowed_origins
        .iter()
        .filter_map(|origin| HeaderValue::from_str(origin).ok())
        .collect();
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE, header::ACCEPT])
        .max_age(Duration::from_secs(600))
}

/// Extracts the `Authorization` header with a Bearer access token, verifies the
/// JWT, and injects claims.
///
/// Only the exact paths in [`PUBLIC_PATHS`] skip authentication.
pub async fn auth_middleware(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();

    if is_public_path(&path) {
        return next.run(req).await;
    }

    let mut req = req;
    let token = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| unauthorized("Missing Bearer token"))
        .and_then(|t| {
            auth::verify_token(&state.jwt_secret, t, auth::TokenKind::Access)
                .map_err(|_| unauthorized("Invalid or expired token"))
        });

    match token {
        Ok(claims) => {
            req.extensions_mut().insert(claims);
            next.run(req).await
        }
        Err(resp) => resp,
    }
}

/// Deprecation middleware that attaches `Sunset`, `Deprecation`, and `Link`
/// headers to legacy v1 endpoints with a v2 successor (ADR 009).
pub async fn deprecation_middleware(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let mut response = next.run(req).await;

    // Only the v1 ledger path is deprecated in this simulation.
    if path == "/api/ledger/transactions" {
        response.headers_mut().insert(
            "Sunset",
            axum::http::HeaderValue::from_static("Sun, 01 Jan 2027 00:00:00 GMT"),
        );
        response
            .headers_mut()
            .insert("Deprecation", axum::http::HeaderValue::from_static("true"));
        response.headers_mut().insert(
            "Link",
            axum::http::HeaderValue::from_static(
                "</api/v2/ledger/transactions>; rel=\"successor-version\"",
            ),
        );
    }

    response
}

/// Rate limiting middleware with fixed-window per-client limits on write endpoints.
///
/// Login, registration, Google sign-in, and token refresh each get their own
/// bucket; other writes share a general write bucket. Returns HTTP 429 with a
/// `Retry-After` header when the limit is exceeded.
pub async fn rate_limit_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let is_write = matches!(
        method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    if !is_write {
        return next.run(req).await;
    }

    let path = req.uri().path().to_string();
    let (bucket, limit, window) = match path.as_str() {
        "/api/auth/login" => ("login", 10, 60u64),
        "/api/auth/register" => ("register", 10, 3600u64),
        "/api/auth/refresh" => ("refresh", 60, 60u64),
        "/api/auth/google" => ("google", 10, 60u64),
        _ => ("write", 120, 60u64),
    };

    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|connect_info| connect_info.0.ip());
    let client = resolve_client_ip(req.headers(), peer, state.trust_proxy_headers);
    let key = format!("{bucket}:{client}");

    if let Err(retry_after) = state.rate_limiter.check(&key, limit, window).await {
        let mut response = (
            StatusCode::TOO_MANY_REQUESTS,
            axum::Json(json!({ "error": "Rate limit exceeded. Try again later." })),
        )
            .into_response();
        let retry_after = HeaderValue::from_str(&retry_after.to_string())
            .unwrap_or_else(|_| HeaderValue::from_static("60"));
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, retry_after);
        return response;
    }

    next.run(req).await
}

/// Helper for creating a 401 JSON response.
fn unauthorized(message: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(json!({ "error": message })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::{
        build_cors_layer, is_public_path, resolve_client_ip, RateLimiter, RateLimiterState,
    };
    use axum::body::Body;
    use axum::http::{HeaderMap, HeaderValue, Request};
    use axum::routing::get;
    use axum::Router;
    use tower::ServiceExt;

    #[test]
    fn public_route_check_is_exact_not_prefix_based() {
        assert!(is_public_path("/api/auth/login"));
        assert!(is_public_path("/api/auth/register"));
        assert!(is_public_path("/api/auth/refresh"));
        assert!(is_public_path("/api/auth/google"));
        assert!(is_public_path("/api/auth/providers"));
        assert!(is_public_path("/health"));
        assert!(is_public_path("/livez"));
        assert!(is_public_path("/readyz"));

        // `/api/auth/me` and anything else under /api/auth/ now require a token.
        assert!(!is_public_path("/api/auth/me"));
        assert!(!is_public_path("/api/auth/"));
        assert!(!is_public_path("/api/auth/login/extra"));
        assert!(!is_public_path("/api/transactions"));
        assert!(!is_public_path("/swagger-ui"));
    }

    #[tokio::test]
    async fn rate_limiter_rejects_after_limit_and_reports_retry_after() {
        let limiter = RateLimiter::new();
        for _ in 0..3 {
            assert_eq!(
                limiter.check_at("login:1.2.3.4", 3, 60, 1_000).await,
                Ok(())
            );
        }
        assert_eq!(
            limiter.check_at("login:1.2.3.4", 3, 60, 1_030).await,
            Err(30)
        );
        // A different bucket key is unaffected.
        assert_eq!(
            limiter.check_at("write:1.2.3.4", 3, 60, 1_030).await,
            Ok(())
        );
        // The window resets after it elapses.
        assert_eq!(
            limiter.check_at("login:1.2.3.4", 3, 60, 1_061).await,
            Ok(())
        );
    }

    #[tokio::test]
    async fn rate_limiter_map_is_bounded_and_evicts_oldest_entries() {
        let limiter = RateLimiter::with_max_keys(2);
        assert_eq!(limiter.check_at("a", 5, 60, 100).await, Ok(()));
        assert_eq!(limiter.check_at("b", 5, 60, 101).await, Ok(()));
        assert_eq!(limiter.check_at("c", 5, 60, 102).await, Ok(()));
        assert_eq!(limiter.len().await, 2);

        // `a` was the oldest and got evicted, so its next request starts fresh.
        assert_eq!(limiter.check_at("a", 5, 60, 103).await, Ok(()));
        assert_eq!(limiter.check_at("b", 5, 60, 103).await, Ok(()));
        assert_eq!(limiter.len().await, 2);

        let state = RateLimiterState::new();
        for _ in 0..2 {
            assert!(state.check("shared", 2, 60).await.is_ok());
        }
        assert!(state.check("shared", 2, 60).await.is_err());
    }

    #[test]
    fn forwarded_headers_are_ignored_unless_trusted() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.9"));
        let peer = Some("10.0.0.5".parse().unwrap());
        assert_eq!(resolve_client_ip(&headers, peer, false), "10.0.0.5");
        assert_eq!(resolve_client_ip(&headers, peer, true), "203.0.113.9");
    }

    #[test]
    fn rightmost_forwarded_entry_wins_over_client_supplied_entries() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("6.6.6.6, 203.0.113.9"),
        );
        assert_eq!(resolve_client_ip(&headers, None, true), "203.0.113.9");
    }

    #[test]
    fn malformed_forwarded_headers_fall_back_to_peer() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", HeaderValue::from_static("not-an-ip"));
        headers.insert("x-real-ip", HeaderValue::from_static("198.51.100.7"));
        let peer = Some("10.0.0.5".parse().unwrap());
        assert_eq!(resolve_client_ip(&headers, peer, true), "198.51.100.7");
        assert_eq!(resolve_client_ip(&headers, None, false), "unknown");
    }

    fn cors_router() -> Router {
        Router::new()
            .route("/ping", get(|| async { "pong" }))
            .layer(build_cors_layer(&["https://app.example.com".to_string()]))
    }

    #[tokio::test]
    async fn cors_allows_listed_origins_and_omits_headers_for_others() {
        let response = cors_router()
            .oneshot(
                Request::builder()
                    .uri("/ping")
                    .header("origin", "https://app.example.com")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response
                .headers()
                .get("access-control-allow-origin")
                .and_then(|value| value.to_str().ok()),
            Some("https://app.example.com")
        );

        let response = cors_router()
            .oneshot(
                Request::builder()
                    .uri("/ping")
                    .header("origin", "https://evil.example.com")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(response
            .headers()
            .get("access-control-allow-origin")
            .is_none());
    }

    #[tokio::test]
    async fn cors_preflight_advertises_only_the_configured_methods_and_headers() {
        let response = cors_router()
            .oneshot(
                Request::builder()
                    .method("OPTIONS")
                    .uri("/ping")
                    .header("origin", "https://app.example.com")
                    .header("access-control-request-method", "POST")
                    .header(
                        "access-control-request-headers",
                        "authorization,content-type",
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(response
            .headers()
            .get("access-control-allow-origin")
            .is_some());
        let methods = response
            .headers()
            .get("access-control-allow-methods")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_uppercase();
        assert!(methods.contains("POST"));
        assert!(!methods.contains("TRACE"));
        let headers = response
            .headers()
            .get("access-control-allow-headers")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        assert!(headers.contains("authorization"));
        assert!(response
            .headers()
            .get("access-control-allow-credentials")
            .is_none());
    }
}
