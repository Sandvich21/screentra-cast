#!/usr/bin/env bash
# Run a command against a throwaway PostgreSQL cluster.
#
#   tools/test-postgres.sh                 # cargo test --bin screentra-cast
#   tools/test-postgres.sh cargo test esign
#
# The Rust tests read TEST_DATABASE_URL (a libpq key=value or postgres:// URL
# for a role that may CREATE DATABASE). Each test gets its own database cloned
# from a migrated template, so tests run in parallel without sharing state.
#
# If TEST_DATABASE_URL is already set (for example a CI Postgres service), the
# command runs against it and no cluster is started. Otherwise this script runs
# initdb into a temporary directory, starts postgres on TEST_PG_PORT (default
# 55432, loopback only, trust auth, fsync off), runs the command, then stops the
# cluster and deletes it.
set -euo pipefail

if [ "$#" -eq 0 ]; then
    set -- cargo test --bin screentra-cast
fi

if [ -n "${TEST_DATABASE_URL:-}" ]; then
    exec "$@"
fi

PGBIN="${PGBIN:-}"
if [ -z "$PGBIN" ]; then
    if command -v pg_config >/dev/null 2>&1 && [ -x "$(pg_config --bindir)/initdb" ]; then
        PGBIN="$(pg_config --bindir)"
    else
        PGBIN="$(ls -d /usr/lib/postgresql/*/bin 2>/dev/null | sort -V | tail -1)"
    fi
fi
if [ -z "$PGBIN" ] || [ ! -x "$PGBIN/initdb" ]; then
    echo "test-postgres: initdb not found; install PostgreSQL (apt install postgresql) or set PGBIN" >&2
    exit 2
fi

PORT="${TEST_PG_PORT:-55432}"
DIR="$(mktemp -d "${TMPDIR:-/tmp}/screentra-test-pg.XXXXXX")"
cleanup() {
    "$PGBIN/pg_ctl" -D "$DIR/data" -m immediate stop >/dev/null 2>&1 || true
    rm -rf "$DIR"
}
trap cleanup EXIT

"$PGBIN/initdb" -D "$DIR/data" -U postgres -A trust --no-sync -E UTF8 >"$DIR/initdb.log" 2>&1 \
    || { cat "$DIR/initdb.log" >&2; exit 2; }
"$PGBIN/pg_ctl" -D "$DIR/data" -l "$DIR/postgres.log" -w -o \
    "-p $PORT -k $DIR -c listen_addresses=127.0.0.1 -c fsync=off -c synchronous_commit=off -c full_page_writes=off -c max_connections=400" \
    start >/dev/null \
    || { cat "$DIR/postgres.log" >&2; exit 2; }

export TEST_DATABASE_URL="host=127.0.0.1 port=$PORT user=postgres dbname=postgres"
export PATH="$PGBIN:$PATH"   # pg_dump / pg_restore used by the backup tests
echo "test-postgres: PostgreSQL $("$PGBIN/postgres" --version | awk '{print $3}') on port $PORT" >&2
"$@"
