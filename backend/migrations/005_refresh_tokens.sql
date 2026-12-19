-- Rotating refresh tokens.
--
-- Each login creates a token family (`family_id`). A refresh rotates the token:
-- the old row is marked revoked and linked to its replacement, and a new row in
-- the same family is issued. Replaying a revoked token outside the short grace
-- window revokes the whole family. Rows are keyed by the JWT `jti` and store the
-- SHA-256 hash of the token string.
CREATE TABLE refresh_tokens (
    id UUID PRIMARY KEY,
    family_id UUID NOT NULL,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash TEXT NOT NULL UNIQUE,
    expires_at TIMESTAMPTZ NOT NULL,
    revoked_at TIMESTAMPTZ,
    replaced_by_id UUID REFERENCES refresh_tokens(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_refresh_tokens_family_id ON refresh_tokens (family_id);
CREATE INDEX idx_refresh_tokens_user_expires_at ON refresh_tokens (user_id, expires_at);
