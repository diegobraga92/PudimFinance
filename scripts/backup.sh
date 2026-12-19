#!/usr/bin/env bash
# Creates a timestamped, optionally encrypted PostgreSQL dump.
#
# Development (root docker-compose.yml):
#   ./scripts/backup.sh
#
# Production (deploy/compose.prod.yml):
#   COMPOSE_FILE=deploy/compose.prod.yml COMPOSE_ENV_FILE=deploy/.env ./scripts/backup.sh
#
# Optional encryption with AES-256 (the passphrase is read from the environment
# and never stored by this script):
#   BACKUP_PASSPHRASE='...' ./scripts/backup.sh  -> backups/pudimfinance-<ts>.sql.enc
set -euo pipefail
umask 077

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

COMPOSE_FILE="${COMPOSE_FILE:-docker-compose.yml}"
COMPOSE_ENV_FILE="${COMPOSE_ENV_FILE:-}"
if [ -n "$COMPOSE_ENV_FILE" ] && [ -f "$COMPOSE_ENV_FILE" ]; then
    set -a
    # shellcheck disable=SC1090
    . "$COMPOSE_ENV_FILE"
    set +a
fi
DB_SERVICE="${BACKUP_SERVICE:-postgres}"
DB_USER="${BACKUP_USER:-${POSTGRES_USER:-pudim}}"
DB_NAME="${BACKUP_DB_NAME:-${POSTGRES_DB:-pudimfinance}}"

compose() {
    if [ -n "$COMPOSE_ENV_FILE" ]; then
        docker compose --env-file "$COMPOSE_ENV_FILE" -f "$COMPOSE_FILE" "$@"
    else
        docker compose -f "$COMPOSE_FILE" "$@"
    fi
}

mkdir -p backups
STAMP=$(date +%Y%m%d-%H%M%S)
OUT="backups/pudimfinance-${STAMP}.sql"

echo "Backing up ${DB_NAME} from service ${DB_SERVICE} → ${OUT}"

if [ -n "${BACKUP_PASSPHRASE:-}" ]; then
    OUT="${OUT}.enc"
    compose exec -T "$DB_SERVICE" pg_dump -U "$DB_USER" -d "$DB_NAME" \
        | openssl enc -aes-256-cbc -pbkdf2 -salt -pass env:BACKUP_PASSPHRASE -out "$OUT"
else
    compose exec -T "$DB_SERVICE" pg_dump -U "$DB_USER" -d "$DB_NAME" > "$OUT"
fi

if [ ! -s "$OUT" ]; then
    echo "Backup failed: ${OUT} is empty" >&2
    exit 1
fi
chmod 600 "$OUT"

echo "Done: ${OUT} ($(du -h "$OUT" | cut -f1))"
echo "Test restores regularly with ./scripts/restore.sh ${OUT}"
