# Cold-standby backup and restore

Use this runbook to take a consistent backup, copy it off the primary, and
restore it onto a stopped standby host. Players still need a manual server URL
change until a later release adds a server list.

## Take a backup

Either path writes a timestamped archive that includes the PostgreSQL dump, the
install directory (`app/`), the data directory (`data/`), and
`data/backup-manifest.json`.

- **Dashboard / API:** Settings → Backups, or `POST /api/backups`. The server
  pauses writes for the snapshot and then restores the previous read-only
  setting. If an admin had already turned read-only maintenance on, it stays on.
- **CLI (service stopped or running):**

  ```sh
  sudo -u board screentra-cast --backup-create /var/backups/screentra-cast
  ```

  The command does not start the HTTP server. When the service is running, the
  CLI asks it to pause writes, then dumps Postgres and files.

Encrypted backups (`*.tar.gz.enc`) need the same
`SCREENTRA_BACKUP_ENCRYPTION_KEY_FILE` on the standby. See
`docs/runbooks/backup-encryption.md`.

## Copy the archive off-box

Copy the `.tar.gz` (or `.tar.gz.enc`) and, if present, the matching
`.meta.json` sidecar to storage that is not the primary disk. Keep the
encryption key off that same copy.

## Verify before restore

On the standby, with the service stopped:

```sh
sudo -u board screentra-cast --backup-restore /path/to/backup.tar.gz --dry-run
```

Dry-run checks the archive, dump, and manifest (when present) and prints the
restore plan. It does not change files or Postgres. Older archives without
`data/backup-manifest.json` still restore.

A manifest whose `schema_migrations` lists an id this binary does not know is
rejected: upgrade the standby binary first.

## Restore on the standby

1. Install the same (or newer) Screentra Cast release on the standby.
2. Stop `screentra-cast-server`.
3. Restore:

   ```sh
   sudo -u board screentra-cast --backup-restore /path/to/backup.tar.gz
   ```

4. Start the service. Confirm `GET /api/system/readiness`.

Restore replaces the install dir and `$SIGNAGE_DATA_DIR`, loads
`data/postgresql.sql`, and keeps `*.pre-restore-<ts>` copies of the previous
trees. If the archive used the legacy media layout (`app/uploads`,
`app/trash`), restore runs the same verified move as
`--migrate-media-root`. Symlinks in the archive are rejected.

## Point players at the new server

Players trust one server URL (`RIPLEY_SERVER_URL` or
`~/.local/share/screentra-client/server`). Until a later release adds a server
list, update that URL on each player (or reinstall with the new URL) and
restart the player services.

## Certificates and the Screentra Cast CA

Players trust the Screentra Cast CA
(`screentra-cast-signage-ca.crt` on the client), not the public OS store. The
standby must present a certificate issued by **that same CA**.

- Prefer restoring the archived install `certs/` directory (the backup already
  includes it).
- Or copy `certs/` from the primary, including the local CA key if the standby
  must issue a new server certificate.
- A freshly generated CA on the standby will make player HTTPS fail until every
  client is given the new CA.

The published `static/install/screentra-cast-signage-ca.crt` is only a copy;
`certs/` is authoritative.

## Media layout

Current media lives under the data directory:

- `$SIGNAGE_DATA_DIR/uploads/<category>/`
- `$SIGNAGE_DATA_DIR/trash/`

Default `SIGNAGE_DATA_DIR` is `/home/board/data`. After an upgrade from a
release that stored media next to the server, leftover rollback copies are:

- `<cwd>/uploads.migrated-<timestamp>`
- `<cwd>/trash.migrated-<timestamp>`

Do not delete those until the new layout is confirmed. Reverse the move with
`screentra-cast --migrate-media-root --reverse` if you must run an older
release that still reads `./uploads`.

## Hash migration and other rollback copies

Content-hashed media keeps aliases so old `/uploads/<category>/<name>` URLs
still work. Rollback of hashing:

```sh
sudo systemctl stop screentra-cast-server
sudo -u board screentra-cast --migrate-media-hashes --reverse
```

Other one-time imports leave files with a `.migrated` suffix (for example
leftover `addon-client-status/*.json.migrated`). Keep those until you no longer
need to roll back. A pre-change backup remains the last-resort restore.

## What a promoted standby does not have

In-memory nudge observations and client screenshots start empty. Screenshots
are re-sent by clients; nudge state refills on the next heartbeat. See
`docs/runbooks/durable-state.md`.
