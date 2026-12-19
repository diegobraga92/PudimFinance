# Deployment runbook

This runbook covers the private production stack in `deploy/compose.prod.yml`:
PostgreSQL, the Rust backend, the static web client, and a Caddy gateway. The
supported topology is a single host — a free-tier private cloud VM (for example
an Oracle Cloud Always Free Ampere instance) or a home server — attached to a
Tailscale tailnet. Nothing is published on a public interface. For local
development use the root `docker-compose.yml` instead.

## Topology

```text
tailnet client ──HTTPS──▶ tailscale serve (TLS, host) ──HTTP──▶ 127.0.0.1:8080 gateway (Caddy)
                                                                   ├──▶ web:8080      static SPA
                                                                   ├──▶ backend:3000  /api, /health, /livez, /readyz
                                                                   │        └──▶ postgres:5432 (internal network)
                                                                   └──▶ 404 for /metrics, /swagger-ui, /api-docs
```

- Only the gateway publishes a port, and only on `127.0.0.1`. Nothing listens on
  a public interface, so the cloud firewall needs no inbound rules beyond SSH.
- `tailscale serve --bg --https=443 http://127.0.0.1:8080` terminates TLS for
  the tailnet and forwards to the loopback port. Tailscale overwrites
  `X-Forwarded-For` with the tailnet client address, and Docker presents the
  proxy connection to Caddy from a private bridge address.
- Caddy trusts private-range peers (`trusted_proxies static private_ranges`
  with `trusted_proxies_strict`), resolves the client from the right-most
  forwarded entry, and replaces the upstream headers with that single address
  (`header_up X-Forwarded-For {client_ip}`). The backend reads it because
  `TRUST_PROXY_HEADERS=true`, so rate limits key on the real tailnet client and
  spoofed leading entries are discarded.
- The gateway blocks `/metrics`, `/swagger-ui`, and `/api-docs` with 404 and
  adds HSTS, nosniff, frame-deny, referrer-policy, and a strict CSP. The CSP
  allows `https://cdn.jsdelivr.net` because the browser receipt scanner
  (`tesseract.js`) lazy-loads its worker and Portuguese language data from that
  CDN on first use; self-host those assets to drop the CDN origin if needed.
- PostgreSQL is attached to an internal-only network reachable solely by the
  backend container.
- The native Tauri/Android clients can call the same API origin directly; their
  WebView origins (`tauri://localhost`, `http://tauri.localhost`,
  `https://tauri.localhost`) are accepted in addition to `CORS_ALLOWED_ORIGINS`.

### Why this topology

`deploy/compose.prod.yml` is a single Compose project: `web`, `backend`, and
`postgres` are only resolvable through its internal networks. Splitting edge and
app machines would require a separate Compose file (or an override publishing
the backend on the tailnet) and a Caddyfile with a non-Compose upstream, so a
two-host variant is intentionally not supported by this stack. Keep PostgreSQL
and the backend off the public internet in all cases.

Sizing: 1 vCPU and 2 GB RAM is comfortable; 1 GB works with a 2 GB swap file.
The Compose limits total 1.25 GiB (PostgreSQL 512 MiB, backend 512 MiB, web
128 MiB, gateway 128 MiB), and a 10–20 GB disk holds images, the database, and
several encrypted backups. This fits common always-free tiers such as Oracle
Cloud Always Free Ampere A1.

## Prerequisites

- A host (VM or home server) with SSH access and a regular deploy user
- Administrative (sudo) access to install Docker Engine with Compose v2 and
  Tailscale (or another private VPN / TLS-terminating proxy) — installed below
- `openssl` for generating secrets
- Git access to the repository (cloned in step 5; examples use
  `/opt/pudimfinance`)

## Provisioning the host

These steps assume a fresh Ubuntu 24.04 LTS (or Debian 12) VM from a
free/private cloud tier, but apply equally to a home server. They install
Docker and Tailscale from scratch.

1. **Create the VM without public application ports.** In the provider's
   security list/firewall, allow SSH (TCP 22) only, ideally restricted to your
   own address. Do not open 80, 443, 3000, 5432, or 8080: user traffic arrives
   over Tailscale, which dials out and needs no inbound port. Have an SSH key
   ready and log in as the regular user you will deploy with.

2. **Prepare the OS.**

   ```bash
   sudo apt-get update && sudo apt-get upgrade -y
   sudo apt-get install -y ca-certificates curl git
   # Only on 1 GB instances: add 2 GB of swap so image builds do not OOM.
   sudo fallocate -l 2G /swapfile && sudo chmod 600 /swapfile
   sudo mkswap /swapfile && sudo swapon /swapfile
   echo '/swapfile none swap sw 0 0' | sudo tee -a /etc/fstab
   ```

3. **Install Docker Engine and the Compose plugin.**

   ```bash
   curl -fsSL https://get.docker.com | sudo sh
   sudo usermod -aG docker "$USER"
   # Log out and back in so the docker group membership applies.
   docker compose version
   ```

4. **Install Tailscale and join your tailnet.**

   ```bash
   curl -fsSL https://tailscale.com/install.sh | sudo sh
   sudo tailscale up --ssh
   # Finish the login in a browser. `--ssh` lets you administer the host over
   # the tailnet, so public SSH can be closed after you confirm it works.
   tailscale status
   ```

   Note the node's MagicDNS name (`<host>.<tailnet>.ts.net`); it becomes the web
   origin. Never use `tailscale funnel` for this service — it would expose the
   stack to the public internet.

   If the host runs a local firewall (`ufw`), allow SSH and the tailnet
   interface (`sudo ufw allow in on tailscale0`) before enabling it.

5. **Clone the repository.**

   ```bash
   sudo mkdir -p /opt/pudimfinance && sudo chown "$USER": /opt/pudimfinance
   git clone <repository-url> /opt/pudimfinance
   cd /opt/pudimfinance
   ```

6. Continue with [First deployment](#first-deployment). Once the stack is up,
   confirm the host exposes nothing publicly: `sudo ss -ltnp` must show the
   gateway bound to `127.0.0.1:8080` and no listeners for
   80/443/3000/5432/8080 on `0.0.0.0` or `[::]`.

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

   Set `CORS_ALLOWED_ORIGINS` to the exact HTTPS origin of the web UI — the
   node's MagicDNS name from `tailscale status`, for example
   `https://pudim.<tailnet>.ts.net` (no trailing slash, no path). Production
   startup fails fast if `JWT_SECRET` is missing, short, or looks like a
   placeholder, or if `CORS_ALLOWED_ORIGINS` is missing, contains `*`, or uses
   `http://`.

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
   sudo ss -ltnp | grep -E ':8080\b'                  # 127.0.0.1:8080 only
   ```

   From a tailnet client, check the TLS endpoint
   (`curl -fsS https://<host>.<tailnet>.ts.net/healthz`) and confirm that the
   web UI loads with no console errors. Verify that an unlisted `Origin` gets no
   `Access-Control-Allow-Origin` response header.

## Operating the stack

Run these commands from the repository root (`/opt/pudimfinance`):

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

### Scheduled backups

For unattended backups, keep the passphrase in a mode-600 file readable only by
the deploy user and pass its path through `BACKUP_PASSPHRASE_FILE`. Both
`backup.sh` and `restore.sh` accept it, so the passphrase never appears in the
crontab or the process list.

```bash
install -d -m 700 ~/.config
(umask 077 && openssl rand -base64 32 > ~/.config/pudimfinance-backup.pass)
# Save the same passphrase in your password manager now — it is required to
# restore and cannot be recovered from the encrypted dumps.
chmod 600 ~/.config/pudimfinance-backup.pass

crontab -e
```

Add a daily encrypted backup at 03:15 (adjust the user and paths if the
repository is not at `/opt/pudimfinance`):

```cron
15 3 * * * cd /opt/pudimfinance && COMPOSE_FILE=deploy/compose.prod.yml COMPOSE_ENV_FILE=deploy/.env BACKUP_PASSPHRASE_FILE=/home/deploy/.config/pudimfinance-backup.pass ./scripts/backup.sh >> /home/deploy/pudimfinance-backup.log 2>&1
```

Confirm the first scheduled run succeeds and then copy the dumps off-host. From
another machine on the tailnet (for example a workstation):

```bash
rsync -av --include='*.enc' --exclude='*' \
  deploy@<host>.<tailnet>.ts.net:/opt/pudimfinance/backups/ \
  ~/pudimfinance-backups/
```

Restore from an encrypted dump without a prompt:

```bash
BACKUP_PASSPHRASE_FILE=/home/deploy/.config/pudimfinance-backup.pass \
COMPOSE_FILE=deploy/compose.prod.yml COMPOSE_ENV_FILE=deploy/.env \
  ./scripts/restore.sh backups/pudimfinance-<stamp>.sql.enc
```

Keep at least one copy outside the host and prune old dumps only after verifying
a newer off-host copy.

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
3. Refresh base images and rebuild (the web image also runs `apk upgrade` on
   build to pick up Alpine security patches):

   ```bash
   docker compose --env-file deploy/.env -f deploy/compose.prod.yml pull postgres gateway
   docker compose --env-file deploy/.env -f deploy/compose.prod.yml up -d --build
   ```

4. Check `/readyz` and the backend logs; migrations are applied automatically.

## Troubleshooting

| Symptom | Check |
|---|---|
| Backend exits at startup | Logs show the validation error: missing/weak `JWT_SECRET`, missing/invalid `CORS_ALLOWED_ORIGINS`, or missing `DATABASE_URL`/`POSTGRES_PASSWORD` |
| `/readyz` returns 503 | PostgreSQL container health and `DATABASE_URL` password match |
| Browser requests blocked with CORS error | The exact page origin must be in `CORS_ALLOWED_ORIGINS` (scheme, host, port; no path) |
| 429 responses from one client | The rate limiter is per client IP and route bucket (`Retry-After` reports the wait); ensure `TRUST_PROXY_HEADERS=true` behind the gateway |
| Native app cannot reach the API over HTTPS | Use the tailnet HTTPS address; plain `http://` is rejected from an HTTPS-hosted page in the client |
| Tailnet HTTPS URL returns 502 | Gateway is up but an upstream is unhealthy: check `docker compose … ps` and `/readyz`; Caddy health-checks the `/api` upstream via `/readyz` |
| An app port is reachable from outside the tailnet | Check `sudo ss -ltnp` and the cloud security list; only `127.0.0.1:8080` may listen. Never enable `tailscale funnel` |
| Web UI blank after upgrade | Hard-refresh; `index.html` is `no-store` while `/assets/*` is immutable; the web image caches assets for one year under hashed names |