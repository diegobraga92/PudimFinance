//! Environment-based application configuration.
use std::env;

use anyhow::{anyhow, bail, Context, Result};
use url::Url;

/// Development-only JWT secret used when `JWT_SECRET` is unset outside production.
const DEV_JWT_SECRET: &str = "dev-secret-change-me-in-production";
/// Minimum JWT secret length accepted in production.
const MIN_PRODUCTION_JWT_SECRET_LEN: usize = 32;
/// Substrings that mark a JWT secret as a placeholder rather than a random value.
const PLACEHOLDER_SECRET_MARKERS: &[&str] = &[
    "change-me",
    "change_me",
    "changeme",
    "dev-secret",
    "placeholder",
    "replace_me",
    "replace-me",
    "example",
    "pudim",
];
/// Development RabbitMQ URL used when `EVENTS_ENABLED=true` outside production.
const DEV_RABBITMQ_URL: &str = "amqp://pudim:pudim@localhost:5672";
/// Native Tauri WebView origins accepted by the CORS validator.
const TAURI_ORIGINS: &[&str] = &[
    "tauri://localhost",
    "http://tauri.localhost",
    "https://tauri.localhost",
];
/// Default browser and Tauri origins allowed during local development.
///
/// These match the Vite/Tauri dev server ports plus the desktop WebView
/// origins. Production deployments must list their origins explicitly.
pub const DEV_CORS_ORIGINS: &[&str] = &[
    "http://localhost:1420",
    "http://127.0.0.1:1420",
    "http://localhost:4173",
    "http://127.0.0.1:4173",
    "http://localhost:5173",
    "http://127.0.0.1:5173",
    "tauri://localhost",
    "http://tauri.localhost",
    "https://tauri.localhost",
];

/// Runtime environment profile selected with `APP_ENV`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppEnv {
    /// Local development defaults: permissive CORS list, dev JWT secret, docs on.
    Development,
    /// Hardened defaults: strict validation and diagnostics disabled.
    Production,
}

impl AppEnv {
    /// Parses `APP_ENV`, accepting `development`/`dev` and `production`/`prod`.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "development" | "dev" => Ok(Self::Development),
            "production" | "prod" => Ok(Self::Production),
            other => bail!("APP_ENV must be 'development' or 'production', got '{other}'"),
        }
    }

    /// Returns `true` when the process runs with production hardening.
    pub fn is_production(self) -> bool {
        matches!(self, Self::Production)
    }
}

/// Controls whether new accounts may be created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistrationMode {
    /// Anyone who can reach the API may register and Google sign-in may provision users.
    Open,
    /// Registration is rejected and Google sign-in only signs in existing users.
    Disabled,
}

impl RegistrationMode {
    /// Parses `REGISTRATION_MODE` (`open` or `disabled`).
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "disabled" => Ok(Self::Disabled),
            other => bail!("REGISTRATION_MODE must be 'open' or 'disabled', got '{other}'"),
        }
    }
}

/// Application configuration loaded from environment variables at startup.
#[derive(Clone, Debug)]
pub struct Config {
    /// Runtime profile (`APP_ENV`); defaults to [`AppEnv::Development`].
    pub app_env: AppEnv,
    /// Host address the HTTP server binds to (e.g. `0.0.0.0`).
    pub server_host: String,
    /// Port the HTTP server listens on (e.g. `3000`).
    pub server_port: u16,
    /// PostgreSQL connection URL for the main database.
    pub database_url: String,
    /// Maximum number of connections in the PostgreSQL pool (e.g. 10).
    pub database_pool_max_connections: u32,
    /// Number of seconds to wait when acquiring a connection before timing out (e.g. 10).
    pub database_pool_acquire_timeout_secs: u64,
    /// RabbitMQ connection URL when event publishing is enabled.
    pub rabbitmq_url: Option<String>,
    /// Whether ledger events are published to RabbitMQ (`EVENTS_ENABLED`).
    pub events_enabled: bool,
    /// Secret used to sign JWTs.
    pub jwt_secret: String,
    /// Google OAuth client IDs accepted during ID-token verification.
    pub google_client_ids: Vec<String>,
    /// Optional secret for confidential Google OAuth clients.
    pub google_client_secret: Option<String>,
    /// Client ID associated with [`Self::google_client_secret`].
    pub google_client_secret_client_id: Option<String>,
    /// Optional OpenTelemetry OTLP endpoint (e.g. `http://localhost:4317`).
    pub otel_endpoint: Option<String>,
    /// Explicit browser/native origins allowed by CORS.
    pub cors_allowed_origins: Vec<String>,
    /// Whether Swagger UI and the OpenAPI JSON are served (`ENABLE_API_DOCS`).
    pub enable_api_docs: bool,
    /// Whether `/metrics` is served (`METRICS_ENABLED`).
    pub metrics_enabled: bool,
    /// Whether new accounts can be created (`REGISTRATION_MODE`).
    pub registration_mode: RegistrationMode,
    /// Whether `X-Forwarded-For` / `X-Real-IP` headers are trusted for rate limiting.
    pub trust_proxy_headers: bool,
    /// Maximum duration of a request before the timeout layer responds (`REQUEST_TIMEOUT_SECS`).
    pub request_timeout_secs: u64,
}

impl Config {
    /// Builds a [`Config`] from process environment variables.
    ///
    /// Returns an error when configuration is missing or invalid; in production
    /// this includes weak JWT secrets, wildcard or non-HTTPS CORS origins, and
    /// missing `CORS_ALLOWED_ORIGINS`.
    pub fn from_env() -> Result<Self> {
        Self::from_source(|key| env::var(key).ok())
    }

    /// Builds a [`Config`] from an arbitrary key lookup.
    ///
    /// Shared by [`Self::from_env`] and unit tests so validation can be tested
    /// without mutating the process environment.
    pub fn from_source<F>(get: F) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let get_trimmed = |key: &str| {
            get(key)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        };

        let app_env = match get_trimmed("APP_ENV") {
            Some(raw) => AppEnv::parse(&raw)?,
            None => AppEnv::Development,
        };
        let production = app_env.is_production();

        let server_host = get_trimmed("SERVER_HOST").unwrap_or_else(|| "0.0.0.0".into());
        let server_port = parse_u64("SERVER_PORT", get("SERVER_PORT"), 3000)?
            .try_into()
            .map_err(|_| anyhow!("SERVER_PORT must fit in a 16-bit port number"))?;

        let database_url = get("DATABASE_URL")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .context("DATABASE_URL must be set")?;
        let database_pool_max_connections = parse_u64(
            "DATABASE_POOL_MAX_CONNECTIONS",
            get("DATABASE_POOL_MAX_CONNECTIONS"),
            10,
        )?;
        if database_pool_max_connections == 0 {
            bail!("DATABASE_POOL_MAX_CONNECTIONS must be greater than 0");
        }
        let database_pool_acquire_timeout_secs = parse_u64(
            "DATABASE_POOL_ACQUIRE_TIMEOUT_SECS",
            get("DATABASE_POOL_ACQUIRE_TIMEOUT_SECS"),
            10,
        )?;
        if database_pool_acquire_timeout_secs == 0 {
            bail!("DATABASE_POOL_ACQUIRE_TIMEOUT_SECS must be greater than 0");
        }

        let events_enabled = parse_bool("EVENTS_ENABLED", get("EVENTS_ENABLED"), !production)?;
        let rabbitmq_url = if events_enabled {
            match get_trimmed("RABBITMQ_URL") {
                Some(url) => Some(url),
                None if production => {
                    bail!("RABBITMQ_URL must be set when EVENTS_ENABLED=true in production")
                }
                None => Some(DEV_RABBITMQ_URL.to_string()),
            }
        } else {
            None
        };

        let jwt_secret = match get_trimmed("JWT_SECRET") {
            Some(secret) => {
                if production {
                    validate_production_jwt_secret(&secret)?;
                }
                secret
            }
            None if production => bail!(
                "JWT_SECRET must be set in production (generate one with `openssl rand -base64 48`)"
            ),
            None => DEV_JWT_SECRET.to_string(),
        };

        let cors_allowed_origins = match get_trimmed("CORS_ALLOWED_ORIGINS") {
            Some(raw) => parse_origin_list(&raw, production)?,
            None if production => {
                bail!("CORS_ALLOWED_ORIGINS must list the UI origins allowed to call the API")
            }
            None => DEV_CORS_ORIGINS
                .iter()
                .map(|origin| (*origin).to_string())
                .collect(),
        };

        let enable_api_docs = parse_bool("ENABLE_API_DOCS", get("ENABLE_API_DOCS"), !production)?;
        let metrics_enabled = parse_bool("METRICS_ENABLED", get("METRICS_ENABLED"), !production)?;
        let registration_mode = match get_trimmed("REGISTRATION_MODE") {
            Some(raw) => RegistrationMode::parse(&raw)?,
            None if production => RegistrationMode::Disabled,
            None => RegistrationMode::Open,
        };
        let trust_proxy_headers =
            parse_bool("TRUST_PROXY_HEADERS", get("TRUST_PROXY_HEADERS"), false)?;
        let request_timeout_secs =
            parse_u64("REQUEST_TIMEOUT_SECS", get("REQUEST_TIMEOUT_SECS"), 30)?;
        if request_timeout_secs == 0 {
            bail!("REQUEST_TIMEOUT_SECS must be greater than 0");
        }

        Ok(Self {
            app_env,
            server_host,
            server_port,
            database_url,
            database_pool_max_connections: database_pool_max_connections as u32,
            database_pool_acquire_timeout_secs,
            rabbitmq_url,
            events_enabled,
            jwt_secret,
            google_client_ids: get("GOOGLE_CLIENT_IDS")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(ToOwned::to_owned)
                .collect(),
            google_client_secret: get_trimmed("GOOGLE_CLIENT_SECRET"),
            google_client_secret_client_id: get_trimmed("GOOGLE_CLIENT_SECRET_CLIENT_ID"),
            otel_endpoint: get_trimmed("OTEL_EXPORTER_OTLP_ENDPOINT"),
            cors_allowed_origins,
            enable_api_docs,
            metrics_enabled,
            registration_mode,
            trust_proxy_headers,
            request_timeout_secs,
        })
    }

    /// Returns the socket address (`host` and `port`) used to bind the HTTP server.
    pub fn server_addr(&self) -> String {
        format!("{}:{}", self.server_host, self.server_port)
    }
}

/// Parses a boolean environment value, rejecting anything that is not clearly true/false.
fn parse_bool(name: &str, raw: Option<String>, default: bool) -> Result<bool> {
    match raw {
        None => Ok(default),
        Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok(true),
            "false" | "0" | "no" | "off" => Ok(false),
            "" => Ok(default),
            other => bail!("{name} must be a boolean (true/false), got '{other}'"),
        },
    }
}

/// Parses an unsigned integer environment value, failing on malformed input.
fn parse_u64(name: &str, raw: Option<String>, default: u64) -> Result<u64> {
    match raw {
        None => Ok(default),
        Some(raw) if raw.trim().is_empty() => Ok(default),
        Some(raw) => raw
            .trim()
            .parse::<u64>()
            .with_context(|| format!("{name} must be a non-negative integer, got '{raw}'")),
    }
}

/// Rejects weak or placeholder JWT secrets in production.
fn validate_production_jwt_secret(secret: &str) -> Result<()> {
    if secret.chars().count() < MIN_PRODUCTION_JWT_SECRET_LEN {
        bail!(
            "JWT_SECRET must be at least {MIN_PRODUCTION_JWT_SECRET_LEN} characters in production"
        );
    }
    if secret.chars().any(char::is_whitespace) {
        bail!("JWT_SECRET must not contain whitespace");
    }
    let lowered = secret.to_ascii_lowercase();
    if let Some(marker) = PLACEHOLDER_SECRET_MARKERS
        .iter()
        .find(|marker| lowered.contains(**marker))
    {
        bail!("JWT_SECRET looks like a placeholder (contains '{marker}')");
    }
    Ok(())
}

/// Parses a comma-separated origin list, validating and de-duplicating entries.
fn parse_origin_list(raw: &str, production: bool) -> Result<Vec<String>> {
    let mut origins = Vec::new();
    for entry in raw.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let origin = validate_origin(entry, production)?;
        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    if origins.is_empty() {
        bail!("CORS_ALLOWED_ORIGINS must contain at least one origin");
    }
    Ok(origins)
}

/// Validates a single CORS origin and returns its canonical serialization.
fn validate_origin(raw: &str, production: bool) -> Result<String> {
    if raw == "*" {
        bail!("CORS_ALLOWED_ORIGINS must list explicit origins; '*' is not allowed");
    }
    if TAURI_ORIGINS.contains(&raw) {
        return Ok(raw.to_string());
    }

    let url = Url::parse(raw).with_context(|| format!("invalid CORS origin '{raw}'"))?;
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        bail!("CORS origin '{raw}' must use http:// or https://");
    }
    if production && scheme != "https" {
        bail!("CORS origin '{raw}' must use https:// in production");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("CORS origin '{raw}' must not include credentials");
    }
    if url.query().is_some() || url.fragment().is_some() {
        bail!("CORS origin '{raw}' must not include a query or fragment");
    }
    if url.path() != "/" && !url.path().is_empty() {
        bail!("CORS origin '{raw}' must not include a path");
    }
    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("CORS origin '{raw}' must include a host"))?;
    Ok(match url.port() {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

#[cfg(test)]
mod tests {
    use super::{AppEnv, Config, RegistrationMode, DEV_CORS_ORIGINS};

    fn config_from(entries: &[(&str, &str)]) -> anyhow::Result<Config> {
        Config::from_source(|key| {
            entries
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_string())
        })
    }

    fn production_env() -> Vec<(&'static str, &'static str)> {
        vec![
            ("APP_ENV", "production"),
            ("DATABASE_URL", "postgres://pudim:secret@db:5432/pudim"),
            ("JWT_SECRET", "Zt8m3Xr2Qw9Lk4Vb7Nc1Hf6Jd0Ps5Yu8Ae3Ig2Ot9Rk="),
            ("CORS_ALLOWED_ORIGINS", "https://finance.example.com"),
        ]
    }

    #[test]
    fn development_defaults_keep_local_workflow() {
        let config = config_from(&[("DATABASE_URL", "postgres://localhost/pudim")]).unwrap();
        assert_eq!(config.app_env, AppEnv::Development);
        assert!(config.enable_api_docs);
        assert!(config.metrics_enabled);
        assert!(config.events_enabled);
        assert!(config.rabbitmq_url.is_some());
        assert_eq!(config.registration_mode, RegistrationMode::Open);
        assert!(!config.trust_proxy_headers);
        assert_eq!(config.request_timeout_secs, 30);
        assert!(config.otel_endpoint.is_none());
        assert_eq!(
            config.cors_allowed_origins,
            DEV_CORS_ORIGINS
                .iter()
                .map(|origin| origin.to_string())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn database_url_is_required() {
        let error = config_from(&[]).unwrap_err();
        assert!(error.to_string().contains("DATABASE_URL"));
    }

    #[test]
    fn production_defaults_are_hardened() {
        let config = config_from(&production_env()).unwrap();
        assert_eq!(config.app_env, AppEnv::Production);
        assert!(!config.enable_api_docs);
        assert!(!config.metrics_enabled);
        assert!(!config.events_enabled);
        assert!(config.rabbitmq_url.is_none());
        assert_eq!(config.registration_mode, RegistrationMode::Disabled);
        assert_eq!(
            config.cors_allowed_origins,
            vec!["https://finance.example.com".to_string()]
        );
    }

    #[test]
    fn production_requires_strong_jwt_secret() {
        let mut env = production_env();
        env.retain(|(key, _)| *key != "JWT_SECRET");
        assert!(config_from(&env).is_err());

        for weak in [
            "short-secret",
            "dev-secret-change-me-in-production-0123456789",
            "CHANGE_ME_JWT_SECRET_AT_LEAST_32_CHARS",
            "a secret with whitespace and length 0123456789",
        ] {
            let mut env = production_env();
            env.iter_mut()
                .filter(|(k, _)| *k == "JWT_SECRET")
                .for_each(|(_, v)| *v = weak);
            assert!(config_from(&env).is_err(), "'{weak}' must be rejected");
        }
    }

    #[test]
    fn production_requires_cors_origins_without_wildcard_or_http() {
        let mut missing = production_env();
        missing.retain(|(key, _)| *key != "CORS_ALLOWED_ORIGINS");
        assert!(config_from(&missing).is_err());

        for origin in [
            "*",
            "http://finance.example.com",
            "https://finance.example.com/path",
            "https://finance.example.com?a=b",
            "https://user:pass@finance.example.com",
            "ftp://finance.example.com",
        ] {
            let mut env = production_env();
            env.iter_mut()
                .filter(|(k, _)| *k == "CORS_ALLOWED_ORIGINS")
                .for_each(|(_, v)| *v = origin);
            assert!(
                config_from(&env).is_err(),
                "origin '{origin}' must be rejected in production"
            );
        }
    }

    #[test]
    fn cors_origins_are_normalized_and_deduplicated() {
        let config = config_from(&[
            ("DATABASE_URL", "postgres://localhost/pudim"),
            (
                "CORS_ALLOWED_ORIGINS",
                " https://App.Example.com:443/ , https://app.example.com, tauri://localhost, http://tauri.localhost, https://app.example.com ",
            ),
        ])
        .unwrap();
        assert_eq!(
            config.cors_allowed_origins,
            vec![
                "https://app.example.com".to_string(),
                "tauri://localhost".to_string(),
                "http://tauri.localhost".to_string(),
            ]
        );
    }

    #[test]
    fn invalid_booleans_and_modes_fail_fast() {
        assert!(config_from(&[
            ("DATABASE_URL", "postgres://localhost/pudim"),
            ("METRICS_ENABLED", "maybe"),
        ])
        .is_err());
        assert!(config_from(&[
            ("DATABASE_URL", "postgres://localhost/pudim"),
            ("APP_ENV", "staging"),
        ])
        .is_err());
        assert!(config_from(&[
            ("DATABASE_URL", "postgres://localhost/pudim"),
            ("REGISTRATION_MODE", "invite-only"),
        ])
        .is_err());
        assert!(config_from(&[
            ("DATABASE_URL", "postgres://localhost/pudim"),
            ("REQUEST_TIMEOUT_SECS", "0"),
        ])
        .is_err());
    }

    #[test]
    fn production_events_need_an_explicit_broker_url() {
        let mut env = production_env();
        env.push(("EVENTS_ENABLED", "true"));
        assert!(config_from(&env).is_err());

        env.push(("RABBITMQ_URL", "amqps://user:pass@broker:5671"));
        let config = config_from(&env).unwrap();
        assert!(config.events_enabled);
        assert_eq!(
            config.rabbitmq_url.as_deref(),
            Some("amqps://user:pass@broker:5671")
        );
    }

    #[test]
    fn diagnostics_flags_can_be_enabled_in_production() {
        let mut env = production_env();
        env.push(("ENABLE_API_DOCS", "true"));
        env.push(("METRICS_ENABLED", "1"));
        let config = config_from(&env).unwrap();
        assert!(config.enable_api_docs);
        assert!(config.metrics_enabled);
    }
}
