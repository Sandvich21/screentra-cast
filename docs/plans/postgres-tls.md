# Plan: TLS for remote PostgreSQL (audit item 23)

Status: **done in 0.1.18** (`src/db_tls.rs`; runbook `docs/runbooks/postgres-tls.md`). Differences from the plan:
the connector is a small in-tree `MakeTlsConnect` on the existing `tokio-rustls`/`rustls` stack instead of the
`tokio-postgres-rustls` crate (no new dependencies), `sslrootcert=system` uses the bundled webpki roots (no
`rustls-native-certs`), and channel binding (`SCRAM-SHA-256-PLUS`) is not offered. The text below is the original plan.

## Today

- The server connects with `tokio_postgres::NoTls` (`src/postgres.rs` `build_pool` and `connect_url`, plus
  `src/test_db.rs`).
- The supported setup is PostgreSQL on the same machine over a Unix socket or localhost, which the installer
  configures. `build_pool` already logs a warning when a configured host is not local (`remote_tcp_hosts`).
- Backups and restores run `pg_dump`/`psql` with `PGHOST`/`PGPORT`/`PGDATABASE`/`PGUSER`/`PGPASSWORD` from
  `postgres_tool_environment_*` in `src/backup_api.rs`. They don't pass `sslmode`, so libpq uses its default
  (`prefer`).

## Why it is not a one-liner

1. **Connector crate.** `tokio-postgres` needs a `MakeTlsConnect` implementation. Options are
   `tokio-postgres-rustls` (fits the existing rustls 0.23/ring stack) or `postgres-native-tls` (pulls in OpenSSL;
   not wanted). That is a new dependency plus a cargo-audit review.
2. **Pool type.** `deadpool_postgres::Manager` is generic over the TLS connector, so `PostgresStore`, `build_pool` and
   every place that names the manager type change (or need a boxed connector).
3. **Configuration surface.** Honour `sslmode` from the connection string (`disable`, `prefer`, `require`,
   `verify-ca`, `verify-full`), `sslrootcert` for a private CA, and possibly client certificates. tokio-postgres
   parses `sslmode` but only knows `disable`/`prefer`/`require`. Certificate verification modes have to be built
   into the rustls verifier: `verify-full` is the normal WebPKI path with the system or given roots, while
   `verify-ca` needs a verifier that skips the hostname check.
4. **Backup tools.** Pass the same mode to `pg_dump`/`psql` (`PGSSLMODE`, `PGSSLROOTCERT`) so backups don't
   silently fall back to plaintext or fail, and add tests for the tool environment.
5. **Installer and runbook.** Document the server.env settings, and make `server-install.sh` keep using the local
   socket by default.
6. **Tests.** CI uses a local PostgreSQL service without TLS. Add a TLS-enabled PostgreSQL job (self-signed CA)
   that covers `require` and `verify-full`, plus a negative test where a bad CA fails to connect.

## Proposed implementation (target 0.1.18 or later)

1. Add `tokio-postgres-rustls` and a `db_tls.rs` that builds a `MakeRustlsConnect` from `sslmode` and `sslrootcert`
   (system roots through `rustls-native-certs`, or a given PEM). `disable`/`prefer` with a local host keeps `NoTls`.
2. Make `PostgresStore` hold `deadpool_postgres::Pool` built with either connector. deadpool erases the connector
   type behind `Manager::from_config`, so wrap construction in an enum or a generic function.
3. Refuse `sslmode=require` or stronger with a clear startup error if TLS setup fails; never downgrade.
4. Extend `postgres_tool_environment_*` with `PGSSLMODE`/`PGSSLROOTCERT`.
5. Add the CI job and runbook `docs/runbooks/postgres-tls.md`.

Effort estimate: 1-2 days including the CI job. Risk: medium (startup path and backups). Until then, keep
PostgreSQL local or tunnel it (SSH or WireGuard). The startup warning stays.
