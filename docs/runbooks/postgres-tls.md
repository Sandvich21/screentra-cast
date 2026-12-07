# Runbook: TLS to PostgreSQL (0.1.18)

The server and its backups can reach PostgreSQL over TLS. Nothing changes unless you configure it: the default is
`disable`, which is what every release before 0.1.18 did, and the installer's local Unix socket
(`host=/var/run/postgresql`) never uses TLS (PostgreSQL does not offer it on a Unix socket; libpq ignores `sslmode`
there too). Use TLS when PostgreSQL runs on another machine, or on this one over TCP.

## Settings

Put them in the connection string (`SIGNAGE_DATABASE_URL`, `key=value` or `postgres://...?` form) or in
`/home/board/server/server.env`. The connection string wins when both set one.

| Connection string | server.env | Value |
| --- | --- | --- |
| `sslmode` | `SIGNAGE_DATABASE_SSLMODE` | `disable` (default), `prefer`, `require`, `verify-ca`, `verify-full` |
| `sslrootcert` | `SIGNAGE_DATABASE_SSLROOTCERT` | CA certificate(s) as a PEM file, or `system` for the bundled public (Mozilla) roots |
| `sslcert` | `SIGNAGE_DATABASE_SSLCERT` | Optional client certificate chain (PEM) |
| `sslkey` | `SIGNAGE_DATABASE_SSLKEY` | Its private key (PEM, unencrypted); required with `sslcert` |

Modes follow libpq:

- `verify-full`: encrypted; the certificate must chain to `sslrootcert` and name the host. **Use this.**
- `verify-ca`: encrypted; the chain is checked, the host name is not (for servers reached by an address the
  certificate does not name).
- `require`: encrypted, never plain text. Without `sslrootcert` the certificate is not checked (the startup log
  warns); with it, it behaves like `verify-ca`.
- `prefer`: TLS if the server offers it, otherwise plain text (startup warning for a remote host).
- `disable`: plain text (startup warning for a remote host).

`verify-ca`/`verify-full` without `sslrootcert`, `sslcert` without `sslkey` (or the reverse), `sslmode=allow`, an
unreadable or invalid PEM file, or `require`+ mixed with a Unix-socket host in one connection string stop the server
at startup with a clear error; it never silently falls back to plain text. Channel binding (`SCRAM-SHA-256-PLUS`) is not
offered, so do not set `channel_binding=require`; password authentication uses SCRAM-SHA-256 inside the TLS session.

Backups and restores run `pg_dump`/`psql` with the same settings (`PGSSLMODE`, `PGSSLROOTCERT`, `PGSSLCERT`,
`PGSSLKEY`). The files must be readable by the server's user (`board`); keep the key at mode 0600.

## Turn it on

1. Back up first (Settings -> Backups, or the CLI) and copy `server.env`:
   `sudo cp -a /home/board/server/server.env /home/board/server/server.env.pre-tls`.
2. On the PostgreSQL server: `ssl = on` with `ssl_cert_file`/`ssl_key_file` (the certificate must name the host the
   server connects to for `verify-full`), and `hostssl` lines in `pg_hba.conf` for the Screentra Cast role. To make
   plain text impossible, add `hostnossl all <role> 0.0.0.0/0 reject` above them.
3. Copy the CA certificate (and the client certificate and key, if used) to the Screentra Cast server, for example
   `/etc/screentra-cast/postgres-ca.crt`, readable by `board`.
4. Set the connection in `server.env`, for example:

   ```sh
   SIGNAGE_DATABASE_URL=host=db.example.internal port=5432 dbname=screentra_cast user=board password=...
   SIGNAGE_DATABASE_SSLMODE=verify-full
   SIGNAGE_DATABASE_SSLROOTCERT=/etc/screentra-cast/postgres-ca.crt
   ```

5. Restart: `sudo systemctl restart screentra-cast-server`. The log shows
   `PostgreSQL connections use TLS (sslmode=verify-full)`.
6. Check from PostgreSQL: `SELECT usename, ssl, version FROM pg_stat_ssl JOIN pg_stat_activity USING (pid);` shows
   `ssl = t` for the server's connections. Run a backup and confirm it finishes.

## Roll back

Restore the saved `server.env` (`sudo cp -a /home/board/server/server.env.pre-tls /home/board/server/server.env`) or
delete the `SIGNAGE_DATABASE_SSL*` lines and `ssl*` keys from the connection string, restart, and revert the
PostgreSQL `pg_hba.conf`/`ssl` changes if you made them (reload PostgreSQL).

## Tests

`TEST_PG_TLS=1 tools/test-postgres.sh cargo test --bin screentra-cast db_tls` starts a throwaway TLS cluster (a test
CA signs a server certificate for `localhost` and a client certificate) and checks `verify-full`, `verify-ca`,
`require`, `prefer`, `disable` against a TLS-only role, a wrong CA, client-certificate authentication, the pool, and
`psql` with the backup environment. CI runs it with `TEST_PG_TLS_REQUIRED=1`.
