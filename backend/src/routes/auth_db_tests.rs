//! Database-backed tests for registration, login, and refresh-token rotation.
//!
//! Skipped automatically when `DATABASE_URL` is not configured; CI provides a
//! live PostgreSQL service so these run there.

use crate::auth::{self, TokenKind};
use crate::config::RegistrationMode;
use crate::events::EventPublisher;
use crate::middleware::RateLimiterState;
use crate::routes::auth::{
    login, refresh, register, LoginRequest, RefreshRequest, RegisterRequest,
};
use crate::state::AppState;
use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

const TEST_SECRET: &str = "test-secret-0123456789-0123456789-0123456789";

async fn test_pool() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let pool = PgPool::connect(&url).await.ok()?;
    crate::db::run_migrations(&pool)
        .await
        .expect("failed to migrate the test database");
    Some(pool)
}

fn test_state(pool: PgPool, registration_mode: RegistrationMode) -> AppState {
    AppState {
        pg_pool: pool,
        event_publisher: EventPublisher::disabled(),
        jwt_secret: TEST_SECRET.to_string(),
        rate_limiter: RateLimiterState::new(),
        google: None,
        registration_mode,
        trust_proxy_headers: false,
    }
}

fn unique_email() -> String {
    format!("auth-test-{}@example.com", Uuid::new_v4())
}

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn expect_ok(result: ApiResult, context: &str) -> Value {
    match result {
        Ok(Json(value)) => value,
        Err((status, Json(body))) => panic!("{context} failed with {status}: {body}"),
    }
}

fn expect_status(result: ApiResult, expected: StatusCode, context: &str) {
    match result {
        Ok(Json(body)) => panic!("{context} unexpectedly succeeded: {body}"),
        Err((status, _)) => assert_eq!(status, expected, "{context}"),
    }
}

fn token_pair(body: &Value) -> (String, String) {
    (
        body["access_token"]
            .as_str()
            .expect("access token")
            .to_string(),
        body["refresh_token"]
            .as_str()
            .expect("refresh token")
            .to_string(),
    )
}

type RegisterResult = Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)>;

fn expect_register_ok(result: RegisterResult, context: &str) -> Value {
    match result {
        Ok((StatusCode::CREATED, Json(value))) => value,
        Ok((status, Json(body))) => panic!("{context} returned {status}: {body}"),
        Err((status, Json(body))) => panic!("{context} failed with {status}: {body}"),
    }
}

fn expect_register_status(result: RegisterResult, expected: StatusCode, context: &str) {
    match result {
        Ok((status, Json(body))) => {
            panic!("{context} unexpectedly succeeded with {status}: {body}")
        }
        Err((status, _)) => assert_eq!(status, expected, "{context}"),
    }
}

async fn register_user(state: &AppState, email: &str, password: &str) -> Value {
    expect_register_ok(
        register(
            State(state.clone()),
            Json(RegisterRequest {
                email: email.to_string(),
                password: password.to_string(),
                display_name: Some("Test User".to_string()),
            }),
        )
        .await,
        "register",
    )
}

fn refresh_request(token: &str) -> Json<RefreshRequest> {
    Json(RefreshRequest {
        refresh_token: token.to_string(),
    })
}

#[tokio::test]
async fn register_login_and_refresh_rotate_tokens() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let state = test_state(pool.clone(), RegistrationMode::Open);
    let email = unique_email();
    let password = "correct horse battery";

    let registered = register_user(&state, &email, password).await;
    let (access, refresh_token) = token_pair(&registered);
    let access_claims = auth::verify_token(TEST_SECRET, &access, TokenKind::Access).unwrap();
    let user_id = Uuid::parse_str(&access_claims.sub).unwrap();
    assert!(
        auth::verify_token(TEST_SECRET, &refresh_token, TokenKind::Access).is_err(),
        "refresh tokens must not be accepted as Bearer access tokens"
    );

    // Login succeeds with the right password and fails generically otherwise.
    let logged_in = expect_ok(
        login(
            State(state.clone()),
            Json(LoginRequest {
                email: email.clone(),
                password: password.to_string(),
            }),
        )
        .await,
        "login",
    );
    assert_eq!(logged_in["user"]["email"], email);
    expect_status(
        login(
            State(state.clone()),
            Json(LoginRequest {
                email: email.clone(),
                password: "wrong password".to_string(),
            }),
        )
        .await,
        StatusCode::UNAUTHORIZED,
        "login with a wrong password",
    );
    expect_status(
        login(
            State(state.clone()),
            Json(LoginRequest {
                email: unique_email(),
                password: password.to_string(),
            }),
        )
        .await,
        StatusCode::UNAUTHORIZED,
        "login for an unknown email",
    );

    // A role change is picked up on refresh (claims are not trusted blindly).
    sqlx::query("UPDATE users SET role = 'admin' WHERE id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .unwrap();

    let rotated = expect_ok(
        refresh(State(state.clone()), refresh_request(&refresh_token)).await,
        "refresh",
    );
    assert_eq!(rotated["user"]["role"], "admin");
    let (_, rotated_refresh) = token_pair(&rotated);
    assert_ne!(
        rotated_refresh, refresh_token,
        "refresh must rotate the token"
    );

    // A concurrent tab replaying the just-rotated token inside the grace
    // window still succeeds and receives another fresh rotation.
    let grace = expect_ok(
        refresh(State(state.clone()), refresh_request(&refresh_token)).await,
        "grace-window replay",
    );
    let (_, grace_refresh) = token_pair(&grace);
    assert_ne!(grace_refresh, rotated_refresh);

    // Once the grace window has passed, replaying the revoked token is treated
    // as theft and revokes the whole family.
    let old_claims = auth::verify_token(TEST_SECRET, &refresh_token, TokenKind::Refresh).unwrap();
    sqlx::query(
        "UPDATE refresh_tokens SET revoked_at = now() - interval '5 minutes' WHERE id = $1",
    )
    .bind(Uuid::parse_str(&old_claims.jti).unwrap())
    .execute(&pool)
    .await
    .unwrap();
    expect_status(
        refresh(State(state.clone()), refresh_request(&refresh_token)).await,
        StatusCode::UNAUTHORIZED,
        "replay outside the grace window",
    );
    expect_status(
        refresh(State(state.clone()), refresh_request(&rotated_refresh)).await,
        StatusCode::UNAUTHORIZED,
        "refresh after family revocation",
    );
}

#[tokio::test]
async fn registration_can_be_disabled_and_duplicates_conflict() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let disabled = test_state(pool.clone(), RegistrationMode::Disabled);
    expect_register_status(
        register(
            State(disabled),
            Json(RegisterRequest {
                email: unique_email(),
                password: "correct horse battery".to_string(),
                display_name: None,
            }),
        )
        .await,
        StatusCode::FORBIDDEN,
        "registration while disabled",
    );

    let state = test_state(pool, RegistrationMode::Open);
    let email = unique_email();
    register_user(&state, &email, "correct horse battery").await;
    expect_register_status(
        register(
            State(state.clone()),
            Json(RegisterRequest {
                email: email.clone(),
                password: "another valid password".to_string(),
                display_name: None,
            }),
        )
        .await,
        StatusCode::CONFLICT,
        "duplicate registration",
    );

    // Validation failures stay 400 before any database work.
    for (email, password) in [
        (
            "not-an-email".to_string(),
            "correct horse battery".to_string(),
        ),
        (unique_email(), "short".to_string()),
        (unique_email(), "x".repeat(129)),
    ] {
        expect_register_status(
            register(
                State(state.clone()),
                Json(RegisterRequest {
                    email,
                    password,
                    display_name: None,
                }),
            )
            .await,
            StatusCode::BAD_REQUEST,
            "invalid registration payload",
        );
    }
}

#[tokio::test]
async fn refresh_rejects_deleted_users() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let state = test_state(pool.clone(), RegistrationMode::Open);
    let email = unique_email();
    let registered = register_user(&state, &email, "correct horse battery").await;
    let (_, refresh_token) = token_pair(&registered);
    let claims = auth::verify_token(TEST_SECRET, &refresh_token, TokenKind::Refresh).unwrap();
    let user_id = Uuid::parse_str(&claims.sub).unwrap();

    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .unwrap();

    expect_status(
        refresh(State(state.clone()), refresh_request(&refresh_token)).await,
        StatusCode::UNAUTHORIZED,
        "refresh for a deleted user",
    );
}
