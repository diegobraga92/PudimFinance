FROM rust:1.98-slim-bookworm AS builder

WORKDIR /app

RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config \
    libssl-dev \
    && rm -rf /var/lib/apt/lists/*

# Dependency cache layer: build empty stubs against the locked dependency set.
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src/bin \
    && echo "fn main() {}" > src/main.rs \
    && echo "fn main() {}" > src/bin/gen-openapi.rs \
    && cargo build --release --locked --bin backend 2>/dev/null || true \
    && rm -rf src

# utoipa-swagger-ui's build script downloads the Swagger UI bundle with curl.
RUN apt-get update && apt-get install -y --no-install-recommends curl \
    && rm -rf /var/lib/apt/lists/*

COPY src/ src/
COPY migrations/ migrations/

RUN touch src/main.rs src/bin/gen-openapi.rs \
    && cargo build --release --locked --bin backend

# ── Runtime ──────────────────────────────────────────────────────────────────
FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    libssl3 \
    curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 pudim \
    && useradd --system --uid 10001 --gid pudim --no-create-home --shell /usr/sbin/nologin pudim

WORKDIR /app
COPY --from=builder /app/target/release/backend /app/backend
COPY --from=builder /app/migrations/ /app/migrations/

USER 10001:10001
EXPOSE 3000

HEALTHCHECK --interval=15s --timeout=3s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:3000/livez || exit 1

CMD ["/app/backend"]