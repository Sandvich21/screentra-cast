# Durable state

Screentra Cast keeps durable state in two places. The existing full backup
archives both: `pg_dump` of Postgres, plus the install directory and
`$SIGNAGE_DATA_DIR`.

## Postgres

Covered by `pg_dump`:

- Core tables (layouts, clients, schedules, sessions, users, and the rest of
  the schema)
- `addon_storage` (namespaced add-on key/value documents)
- `client_addon_status` (latest add-on status report per client)
- `server_runtime_state` (host-wide flags, including read-only maintenance)

`src/state_store.rs` is the shared API for this key/value and document state.
New features should use it instead of writing JSON files under the data
directory.

Read-only maintenance (`enabled`, `reason`, `since`, `updated_by`) is stored
under the `read_only_maintenance` key and reloaded at startup.

The **Show Emergency page** toggle is stored under `show_emergency_page`.
The default is written only when that key is absent. Later starts and
upgrades leave an existing value unchanged. See `docs/settings.md`.

Player check-in policy (`base_seconds`, `min_seconds`, `max_seconds`,
`backoff_multiplier`, `backoff`) may be stored under the `checkin_policy` key.
Environment variables `SIGNAGE_CHECKIN_*` supply defaults; a runtime-state row
overrides those values.

On first start after this change, leftover
`$SIGNAGE_DATA_DIR/addon-client-status/*.json` files (and a legacy
`./addon-client-status` directory if one is present) are imported when Postgres
has no row for that client. Imported files are renamed with a `.migrated`
suffix. Existing Postgres rows are kept. Malformed files are skipped and left
in place.

## Files kept on disk

These stay on disk by design and are included in the full backup archive:

- Signed add-on packages: `addons-v2/`, `addons/`
- Secrets and keys: `addon-secrets/`, `signing.key`, `google-directory.key`,
  `emergency-webhook.key`,
  `esign/google-service-account.json`
- `esign/pdfs`
- `certs`
- Media: `$SIGNAGE_DATA_DIR/uploads` and `$SIGNAGE_DATA_DIR/trash`

## In-memory state

These live in the running process only:

- `NUDGE_REGISTRY` (`observed_layouts` and last-nudge times)
- Client screenshots

A promoted standby starts without them. Screenshots are re-sent by clients.
Nudge observations refill on the next heartbeat.

Cold-standby backup, restore, CA handling, and media rollback copies are in
`docs/runbooks/cold-standby.md`.
