# Deployment runbook

This runbook covers the private production stack in `deploy/compose.prod.yml`:
PostgreSQL, the Rust backend, the static web client, and a Caddy gateway, all
on one host and reachable only over a private network (for example a Tailscale
tailnet). For local development use the root `docker-compose.yml` instead.

## Topology

```text
tailnet client ──HTTPS──▶ tailscale serve (TLS, host) ──HTTP──▶ 127.0.0.1:8080 gateway (Caddy)
                                                                   ├──▶ web:8080      static SPA
                                                                   └──▶ backend:3000  /api, /health, /livez, /readyz
                                                                          └──▶ postgres:5432 (internal network)
```

- Only the gateway publishes a port, and only on `127.0.0.1`. Nothing listens on
  a public interface.
- `tailscale serve --bg --https=443 http://127.0.0.1:8080` terminates TLS for
  the tailnet and forwards to the gateway. Caddy trusts the loopback proxy so
  `X-Forwarded-For` reaches the backend (`TRUST_PROXY_HEADERS=true`).
- The gateway blocks `/metrics`, `/swagger-ui`, and `/api-docs` with 404 and
  adds HSTS, nosniff, frame-deny, referrer-policy, and a strict CSP.
- PostgreSQL is attached to an internal-only network reachable solely by the
  backend container.
- The native Tauri/Android clients can call the same API origin directly; their
  WebView origins (`tauri://localhost`, `http://tauri.localhost`,
  `https://tauri.localhost`) are accepted in addition to `CORS_ALLOWED_ORIGINS`.

### Two-host variant (optional)

If you split edge and app machines (for example two free-tier VMs on one
tailnet), run `gateway` + `web` on the edge host and `postgres` + `backend` on
the app host with the same Compose file, or point the gateway upstream at the
app host's tailnet address instead of the Compose service name. Keep PostgreSQL
and the backend off the public internet in both cases.

## Prerequisites

- Docker Engine with Compose v2
- Tailscale (or another private VPN / TLS-terminating proxy) on the host
- `openssl` for generating secrets

## First deployment

1. **Create the environment file.**

   ```bash
   cp deploy/.env.example deploy/.env
   chmod 600 deploy/.env
   ```

2. **Generate secrets** and replace the `CHANGE_ME` placeholders in
   `deploy/.env`:

   ```bash
   openssl rand -hex 24     # POSTGRES_PASSWORD (also paste into DATABASE_URL)
   openssl rand -base64 48  # JWT_SECRET (>= 32 chars, no whitespace)
   ```

   Set `CORS_ALLOWED_ORIGINS` to the exact HTTPS origin of the web UI (for
   example `https://pudim.<tailnet>.ts.net`). Production startup fails fast if
   `JWT_SECRET` is missing, short, or looks like a placeholder, or if
   `CORS_ALLOWED_ORIGINS` is missing, contains `*`, or uses `http://`.

3. **Create your account on first boot.** Registration is disabled by default
   in production. Temporarily set `REGISTRATION_MODE=open`, start the stack,
   register your account (or sign in with Google to link it), then set
   `REGISTRATION_MODE=disabled` and recreate the backend:

   ```bash
   docker compose --env-file deploy/.env -f deploy/compose.prod.yml up -d --build
   # register through the web UI, then edit deploy/.env:
   #   REGISTRATION_MODE=disabled
   docker compose --env-file deploy/.env -f deploy/compose.prod.yml up -d --force-recreate backend
   ```

   While registration is disabled, password registration returns 403 and
   Google sign-in cannot provision new users; existing users can still sign in.

4. **Expose the gateway to the tailnet.**

   ```bash
   tailscale serve --bg --https=443 http://127.0.0.1:8080
   tailscale serve status
   ```

   Open the printed `https://…ts.net` URL. Enter the same origin in the app's
   Settings → Server screen for native clients.

5. **Verify the deployment.**

   ```bash
   curl -fsS http://127.0.0.1:8080/healthz            # gateway
   curl -fsS http://127.0.0.1:8080/livez              # backend liveness
   curl -fsS http://127.0.0.1:8080/readyz             # backend readiness (PostgreSQL)
   curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/metrics      # 404
   curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/swagger-ui  # 404
   ```

   Also confirm from a tailnet client that an unlisted `Origin` gets no
   `Access-Control-Allow-Origin` response header.

## Operating the stack

```bash
# Start and update
docker compose --env-file deploy/.env -f deploy/compose.prod.yml up -d --build

# Status and logs
docker compose --env-file deploy/.env -f deploy/compose.prod.yml ps
docker compose --env-file deploy/.env -f deploy/compose.prod.yml logs -f backend

# Restart after editing deploy/.env
docker compose --env-file deploy/.env -f deploy/compose.prod.yml up -d --force-recreate backend gateway

# Stop
docker compose --env-file deploy/.env -f deploy/compose.prod.yml down
```

Backend migrations run automatically at startup under a PostgreSQL advisory
lock, so scaling `BACKEND_REPLICAS` does not race migrations. The backend is
stateless; rate-limit counters are per replica.

### What is enabled by default in production

| Flag | Default | Notes |
|---|---|---|
| `REGISTRATION_MODE` | `disabled` | Set to `open` only to create the first account |
| `ENABLE_API_DOCS` | `false` | Swagger UI and `/api-docs` return 404 when off |
| `METRICS_ENABLED` | `false` | `/metrics` is not served when off |
| `EVENTS_ENABLED` | `false` | No RabbitMQ connection or retry task when off |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | unset | No OTLP exporter when unset |
| `TRUST_PROXY_HEADERS` | `true` in `deploy/.env` | Required behind the gateway for per-client rate limits |
| `REQUEST_TIMEOUT_SECS` | `30` | Backend timeout; gateway waits 35 s |

## Backup and restore

Backups are written to `backups/` with mode `0600`. Encrypt them by passing a
passphrase through the environment (the passphrase is never written to disk):

```bash
BACKUP_PASSPHRASE="$(openssl rand -base64 32)" \
COMPOSE_FILE=deploy/compose.prod.yml COMPOSE_ENV_FILE=deploy/.env \
  ./scripts/backup.sh
```

Store the passphrase in a password manager; it is required to restore. Copy
encrypted dumps off-host (another tailnet machine or object storage) and test
restores regularly:

```bash
BACKUP_PASSPHRASE='…' \
COMPOSE_FILE=deploy/compose.prod.yml COMPOSE_ENV_FILE=deploy/.env \
  ./scripts/restore.sh backups/pudimfinance-<stamp>.sql.enc
```

`restore.sh` stops the backend, drops and recreates the database, restores the
dump in a single transaction, and starts the backend again. Set
`RESTORE_FORCE=1` to skip the confirmation prompt.

## Secret rotation

- **JWT_SECRET:** replace the value in `deploy/.env`, recreate the backend.
  Existing access and refresh tokens become invalid immediately; sign in again.
- **POSTGRES_PASSWORD:** generate a new password, update `POSTGRES_PASSWORD` and
  the password inside `DATABASE_URL`, rotate the role inside PostgreSQL
  (`ALTER ROLE pudim WITH PASSWORD '…'`), then recreate `backend` and `postgres`.
  Do this during a maintenance window.
- **Google client secret:** update `GOOGLE_CLIENT_SECRET` in `deploy/.env` and
  recreate `backend`.
- Rotate any credential immediately if `deploy/.env` or a backup passphrase may
  have been exposed. Never commit `deploy/.env`.

## Token and session behavior

- Access tokens live 15 minutes; refresh tokens live 7 days and rotate on every
  refresh. Each refresh hashes the presented token and checks its database row.
- Refresh tokens carry a `typ: refresh` claim and are rejected as Bearer access
  tokens; access tokens are rejected by `/api/auth/refresh`.
- Replaying an already-rotated refresh token outside a 60-second grace window
  revokes the whole token family, forcing a new sign-in (multi-tab races within
  the window are tolerated).
- Deleting a user invalidates their refresh tokens; role/email changes are
  picked up on the next refresh.

## Upgrades

1. Pull the new code and review `deploy/.env.example` for new variables.
2. Take an encrypted backup.
3. Run `docker compose --env-file deploy/.env -f deploy/compose.prod.yml up -d --build`.
4. Check `/readyz` and the backend logs; migrations are applied automatically.

## Troubleshooting

| Symptom | Check |
|---|---|
| Backend exits at startup | Logs show the validation error: missing/weak `JWT_SECRET`, missing/invalid `CORS_ALLOWED_ORIGINS`, or missing `DATABASE_URL`/`POSTGRES_PASSWORD` |
| `/readyz` returns 503 | PostgreSQL container health and `DATABASE_URL` password match |
| Browser requests blocked with CORS error | The exact page origin must be in `CORS_ALLOWED_ORIGINS` (scheme, host, port; no path) |
| 429 responses from one client | The rate limiter is per client IP and route bucket (`Retry-After` reports the wait); ensure `TRUST_PROXY_HEADERS=true` behind the gateway |
| Native app cannot reach the API over HTTPS | Use the tailnet HTTPS address; plain `http://` is rejected from an HTTPS-hosted page in the client |
| Web UI blank after upgrade | Hard-refresh; `index.html` is `no-store` while `/assets/*` is immutable |