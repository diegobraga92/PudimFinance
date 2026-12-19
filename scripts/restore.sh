#!/usr/bin/env bash
# Restores a PostgreSQL dump created by scripts/backup.sh.
#
# Usage:
#   ./scripts/restore.sh backups/pudimfinance-<stamp>.sql
#   BACKUP_PASSPHRASE='...' ./scripts/restore.sh backups/pudimfinance-<stamp>.sql.enc
#   BACKUP_PASSPHRASE_FILE=~/.config/pudimfinance-backup.pass ./scripts/restore.sh <file>
#   COMPOSE_FILE=deploy/compose.prod.yml COMPOSE_ENV_FILE=deploy/.env ./scripts/restore.sh <file>
#
# The target database is dropped and recreated, so the backend is stopped first
# and restarted afterwards. Set RESTORE_FORCE=1 to skip the confirmation prompt.
set -euo pipefail
umask 077

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

INPUT="${1:-}"
if [ -z "$INPUT" ] || [ ! -s "$INPUT" ]; then
    echo "Usage: $0 <backup.sql|backup.sql.enc>" >&2
    exit 2
fi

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

if [ "${RESTORE_FORCE:-0}" != "1" ]; then
    read -r -p "This replaces database '${DB_NAME}' from ${INPUT}. Type 'restore' to continue: " answer
    [ "$answer" = "restore" ] || { echo "Aborted."; exit 1; }
fi

TMP="$(mktemp)"
trap 'rm -f "$TMP"' EXIT

if [[ "$INPUT" == *.enc ]]; then
    if [ -z "${BACKUP_PASSPHRASE:-}" ] && [ -n "${BACKUP_PASSPHRASE_FILE:-}" ]; then
        if [ ! -r "$BACKUP_PASSPHRASE_FILE" ]; then
            echo "Cannot read BACKUP_PASSPHRASE_FILE: ${BACKUP_PASSPHRASE_FILE}" >&2
            exit 2
        fi
        BACKUP_PASSPHRASE="$(<"$BACKUP_PASSPHRASE_FILE")"
        export BACKUP_PASSPHRASE
    fi
    if [ -z "${BACKUP_PASSPHRASE:-}" ]; then
        echo "BACKUP_PASSPHRASE or BACKUP_PASSPHRASE_FILE is required to decrypt ${INPUT}" >&2
        exit 2
    fi
    openssl enc -d -aes-256-cbc -pbkdf2 -pass env:BACKUP_PASSPHRASE -in "$INPUT" > "$TMP"
else
    cp "$INPUT" "$TMP"
fi

if [ ! -s "$TMP" ]; then
    echo "Backup is empty after decoding; refusing to restore" >&2
    exit 1
fi

echo "Stopping backend (if running)..."
compose stop backend >/dev/null 2>&1 || true

echo "Recreating database ${DB_NAME}..."
compose exec -T "$DB_SERVICE" psql -U "$DB_USER" -d postgres -v ON_ERROR_STOP=1 \
    -c "DROP DATABASE IF EXISTS \"${DB_NAME}\" WITH (FORCE)" >/dev/null
compose exec -T "$DB_SERVICE" psql -U "$DB_USER" -d postgres -v ON_ERROR_STOP=1 \
    -c "CREATE DATABASE \"${DB_NAME}\"" >/dev/null

echo "Restoring data..."
compose exec -T "$DB_SERVICE" psql -U "$DB_USER" -d "$DB_NAME" -v ON_ERROR_STOP=1 --single-transaction < "$TMP" >/dev/null

echo "Starting backend..."
compose start backend >/dev/null 2>&1 || true

echo "Restore complete."
