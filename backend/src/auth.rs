use std::fmt::Write as _;

use anyhow::{anyhow, Result};
use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use chrono::Utc;
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Access token lifetime of 15 minutes. Short-lived, refreshed via refresh token.
pub const ACCESS_TOKEN_TTL_SECS: i64 = 15 * 60;
/// Refresh token lifetime, 7 days.
pub const REFRESH_TOKEN_TTL_SECS: i64 = 7 * 24 * 60 * 60;

/// Kind of JWT issued by the server.
///
/// The claim is enforced during verification so a refresh token can never be
/// presented as a Bearer access token (and vice versa).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TokenKind {
    /// Short-lived access token accepted as a Bearer credential.
    Access,
    /// Long-lived refresh token accepted only by `/api/auth/refresh`.
    Refresh,
}

impl TokenKind {
    /// Returns the wire representation stored in the `typ` claim.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Access => "access",
            Self::Refresh => "refresh",
        }
    }
}

/// JWT claims embedded in tokens.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    /// User ID.
    pub sub: String,
    /// User email.
    pub email: String,
    /// Role, either `user` or `admin`.
    pub role: String,
    /// Token type, `access` or `refresh`; enforced on verification.
    pub typ: TokenKind,
    /// Unique token identifier (`jti`).
    pub jti: String,
    /// Token expiry (epoch seconds).
    pub exp: usize,
    /// Token issued-at (epoch seconds).
    pub iat: usize,
}

/// Computes an HMAC-SHA256 JWT signing key from the configured secret.
fn encoding_key(secret: &str) -> EncodingKey {
    EncodingKey::from_secret(secret.as_bytes())
}

fn decoding_key(secret: &str) -> DecodingKey {
    DecodingKey::from_secret(secret.as_bytes())
}

/// Creates a signed JWT with the given subject, role, kind, id and TTL.
pub fn create_token(
    secret: &str,
    user_id: Uuid,
    email: &str,
    role: &str,
    kind: TokenKind,
    jti: Uuid,
    ttl_secs: i64,
) -> Result<String> {
    let now = Utc::now().timestamp();
    let claims = Claims {
        sub: user_id.to_string(),
        email: email.to_string(),
        role: role.to_string(),
        typ: kind,
        jti: jti.to_string(),
        exp: (now + ttl_secs).max(0) as usize,
        iat: now.max(0) as usize,
    };

    encode(&Header::default(), &claims, &encoding_key(secret))
        .map_err(|e| anyhow!("failed to encode token: {}", e))
}

/// Verifies a JWT signature/expiry and enforces the expected token kind.
pub fn verify_token(secret: &str, token: &str, expected_kind: TokenKind) -> Result<Claims> {
    let mut validation = Validation::default();
    // Tokens are issued and verified by this same service, so no clock-skew
    // leeway is needed; expired tokens are rejected immediately.
    validation.leeway = 0;
    let data = decode::<Claims>(token, &decoding_key(secret), &validation)
        .map_err(|e| anyhow!("invalid token: {}", e))?;
    if data.claims.typ != expected_kind {
        return Err(anyhow!(
            "invalid token type: expected {}",
            expected_kind.as_str()
        ));
    }
    if Uuid::parse_str(&data.claims.jti).is_err() {
        return Err(anyhow!("invalid token id"));
    }
    Ok(data.claims)
}

/// Returns the lowercase hex SHA-256 digest of a token, as stored in the database.
pub fn hash_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        write!(&mut out, "{byte:02x}").expect("writing to a String cannot fail");
    }
    out
}

/// Hashes a plaintext password using Argon2id.
pub fn hash_password(password: &str) -> Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| anyhow!("password hashing failed: {}", e))
}

/// Verifies a plaintext password against an Argon2id hash.
pub fn verify_password(password: &str, hash: &str) -> Result<bool> {
    let parsed = PasswordHash::new(hash).map_err(|e| anyhow!("invalid hash: {}", e))?;
    Ok(Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok())
}

#[cfg(test)]
mod tests {
    use super::{
        create_token, hash_token, verify_token, TokenKind, ACCESS_TOKEN_TTL_SECS,
        REFRESH_TOKEN_TTL_SECS,
    };
    use uuid::Uuid;

    const SECRET: &str = "test-secret-for-unit-tests-only-0123456789";

    #[test]
    fn access_and_refresh_tokens_round_trip_with_type() {
        let user_id = Uuid::new_v4();
        let jti = Uuid::new_v4();
        let access = create_token(
            SECRET,
            user_id,
            "user@example.com",
            "user",
            TokenKind::Access,
            jti,
            ACCESS_TOKEN_TTL_SECS,
        )
        .unwrap();
        let refresh = create_token(
            SECRET,
            user_id,
            "user@example.com",
            "user",
            TokenKind::Refresh,
            Uuid::new_v4(),
            REFRESH_TOKEN_TTL_SECS,
        )
        .unwrap();

        let verified = verify_token(SECRET, &access, TokenKind::Access).unwrap();
        assert_eq!(verified.sub, user_id.to_string());
        assert_eq!(verified.typ, TokenKind::Access);
        assert_eq!(verified.jti, jti.to_string());
        assert!(verify_token(SECRET, &refresh, TokenKind::Refresh).is_ok());
        assert!(verify_token(SECRET, &access, TokenKind::Refresh).is_err());
    }

    #[test]
    fn refresh_tokens_are_rejected_as_access_tokens() {
        let refresh = create_token(
            SECRET,
            Uuid::new_v4(),
            "user@example.com",
            "user",
            TokenKind::Refresh,
            Uuid::new_v4(),
            REFRESH_TOKEN_TTL_SECS,
        )
        .unwrap();
        assert!(verify_token(SECRET, &refresh, TokenKind::Access).is_err());
    }

    #[test]
    fn expired_tokens_are_rejected() {
        let expired = create_token(
            SECRET,
            Uuid::new_v4(),
            "user@example.com",
            "user",
            TokenKind::Access,
            Uuid::new_v4(),
            -60,
        )
        .unwrap();
        assert!(verify_token(SECRET, &expired, TokenKind::Access).is_err());
    }

    #[test]
    fn tokens_signed_with_another_secret_are_rejected() {
        let token = create_token(
            SECRET,
            Uuid::new_v4(),
            "user@example.com",
            "user",
            TokenKind::Access,
            Uuid::new_v4(),
            ACCESS_TOKEN_TTL_SECS,
        )
        .unwrap();
        assert!(verify_token(
            "another-secret-0123456789-0123456789",
            &token,
            TokenKind::Access
        )
        .is_err());
    }

    #[test]
    fn token_hashes_are_deterministic_hex_digests() {
        let digest = hash_token("sample-token");
        assert_eq!(digest.len(), 64);
        assert!(digest.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(digest, hash_token("sample-token"));
        assert_ne!(digest, hash_token("sample-token-2"));
    }
}
