#!/usr/bin/env bash
# Per-boot Cloud Agent start. tools/test-postgres.sh looks for initdb via
# pg_config or /usr/lib/postgresql/*/bin, uses OpenSSL for TLS tests, and
# starts its own throwaway cluster unless TEST_DATABASE_URL is already set.
# Leave TEST_DATABASE_URL unset so agent tests match CI.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

if command -v pg_config >/dev/null 2>&1 && [ -x "$(pg_config --bindir)/initdb" ]; then
  PGBIN="$(pg_config --bindir)"
else
  PGBIN="$(ls -d /usr/lib/postgresql/*/bin 2>/dev/null | sort -V | tail -1 || true)"
fi
if [ -z "${PGBIN}" ] || [ ! -x "${PGBIN}/initdb" ]; then
  echo "start: initdb not found; run bash .cursor/install.sh" >&2
  exit 1
fi
if ! command -v openssl >/dev/null 2>&1; then
  echo "start: openssl not found; run bash .cursor/install.sh" >&2
  exit 1
fi

# Packaged cluster is optional for tests (the throwaway cluster uses 55432),
# but agents should have PostgreSQL running.
if command -v pg_isready >/dev/null 2>&1 && pg_isready -q; then
  :
else
  sudo service postgresql start
fi

# CI enables unprivileged user namespaces for add-on host sandbox tests.
if [ -e /proc/sys/kernel/apparmor_restrict_unprivileged_userns ]; then
  sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0 >/dev/null
fi

echo "start: PostgreSQL binaries in ${PGBIN}"
"${PGBIN}/postgres" --version
