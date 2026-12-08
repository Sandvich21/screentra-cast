#!/usr/bin/env bash
# Run a command against a throwaway PostgreSQL cluster.
#
#   tools/test-postgres.sh                 # cargo test --bin screentra-cast
#   tools/test-postgres.sh cargo test destinations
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
#
# TEST_PG_TLS=1 also turns on TLS in that cluster for the PostgreSQL TLS tests
# (src/db_tls.rs): a throwaway CA signs a server certificate for "localhost"
# only (so verify-full to 127.0.0.1 fails the name check) and a client
# certificate for the role "tls_cert". The role "tls_only" may only connect
# over TLS. Paths are exported as TEST_PG_TLS_* (see db_tls tests).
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

TLS_OPTIONS=""
if [ "${TEST_PG_TLS:-}" = 1 ]; then
    TLS="$DIR/tls"
    mkdir -m 700 "$TLS"
    tls_cert() {  # name subject san issuer-prefix
        openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -subj "$2" \
            -keyout "$TLS/$1.key" -out "$TLS/$1.csr" 2>/dev/null
        printf '%s\n' "$3" > "$TLS/$1.ext"
        openssl x509 -req -in "$TLS/$1.csr" -CA "$TLS/$4.crt" -CAkey "$TLS/$4.key" -CAcreateserial \
            -days 2 -sha256 -extfile "$TLS/$1.ext" -out "$TLS/$1.crt" 2>/dev/null
    }
    for ca in ca wrong-ca; do
        openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 2 \
            -subj "/CN=Screentra test $ca" -keyout "$TLS/$ca.key" -out "$TLS/$ca.crt" 2>/dev/null
    done
    tls_cert server "/CN=localhost" "subjectAltName=DNS:localhost" ca
    tls_cert client "/CN=tls_cert" "extendedKeyUsage=clientAuth" ca
    chmod 600 "$TLS"/*.key
    {
        echo "hostnossl all tls_only 0.0.0.0/0 reject"
        echo "hostssl   all tls_only 127.0.0.1/32 trust"
        echo "hostssl   all tls_cert 127.0.0.1/32 cert"
        echo "host      all tls_cert 127.0.0.1/32 reject"
        cat "$DIR/data/pg_hba.conf"
    } > "$DIR/pg_hba.conf"
    mv "$DIR/pg_hba.conf" "$DIR/data/pg_hba.conf"
    TLS_OPTIONS="-c ssl=on -c ssl_cert_file=$TLS/server.crt -c ssl_key_file=$TLS/server.key -c ssl_ca_file=$TLS/ca.crt"
fi

"$PGBIN/pg_ctl" -D "$DIR/data" -l "$DIR/postgres.log" -w -o \
    "-p $PORT -k $DIR -c listen_addresses=127.0.0.1 -c fsync=off -c synchronous_commit=off -c full_page_writes=off -c max_connections=400 $TLS_OPTIONS" \
    start >/dev/null \
    || { cat "$DIR/postgres.log" >&2; exit 2; }

if [ "${TEST_PG_TLS:-}" = 1 ]; then
    "$PGBIN/psql" -q -h "$DIR" -p "$PORT" -U postgres -d postgres -v ON_ERROR_STOP=1 \
        -c "CREATE ROLE tls_only LOGIN; CREATE ROLE tls_cert LOGIN;" >/dev/null
    export TEST_PG_TLS_PORT="$PORT"
    export TEST_PG_TLS_CA="$TLS/ca.crt"
    export TEST_PG_TLS_WRONG_CA="$TLS/wrong-ca.crt"
    export TEST_PG_TLS_CLIENT_CERT="$TLS/client.crt"
    export TEST_PG_TLS_CLIENT_KEY="$TLS/client.key"
fi

export TEST_DATABASE_URL="host=127.0.0.1 port=$PORT user=postgres dbname=postgres"
export PATH="$PGBIN:$PATH"   # pg_dump / pg_restore used by the backup tests
echo "test-postgres: PostgreSQL $("$PGBIN/postgres" --version | awk '{print $3}') on port $PORT" >&2
"$@"
