# AGENTS.md

Guidance for coding agents working in this repository. The `README.md`
Project status section still names older releases; use this file and the
Current status section for the live branch and release tags. There is no
`CLAUDE.md` or `.cursor/rules` tree; keep any future agent rules consistent
with this file.

## Project overview

Screentra Cast is self-hosted **digital signage**: a Rust management server,
Linux player clients, and PostgreSQL. Teams design, schedule, publish, and
monitor layouts on physical displays (up to four per client). Validated server
platform: Debian 13 amd64.

Emergencies stay on phones, radios, and the classroom PA. Digital signage can
show an emergency overlay as a display aid. Hall pass is a **non-emergency**
hallway-traffic tool (`docs/hall-pass.md`).

Latest **stable** release: `v0.1.20`. Current **release candidate** on this
branch: `v0.1.22-rc.27` (`release-tag.txt`). Crate version and first-party
add-on package versions stay `0.1.22` (`Cargo.toml`, add-on `manifest.json`).

## Repository map

| Path | Role |
| --- | --- |
| `src/` | Rust server (`screentra-cast`). `src/main.rs` wires modules. `src/api.rs` is the HTTP surface; `src/api/` holds add-on camera/v2 helpers. Other modules include `postgres.rs`, `auth.rs`, `schedule.rs`, `emergency*.rs`, `hall_pass/`, `camera_rtsp.rs`, `client_updates.rs`, `addons.rs`, `addon_pkg/`, `addon_runtime/`, `printing/`, `interactive_data/`, `google_directory/`, `esign_bridge/`. `src/bin/screentra-addon.rs` packs/verifies add-ons. |
| `static/` | Dashboard and layout editor (`index.html`, `js/editor.js`, `js/inspector-schema.js`, `js/app.js`), player (`player.html`, `js/player.js`), previews, CSS, installers under `static/install/`. |
| `player-client/` | Canonical Linux player scripts (`scripts/screentra-player-*.py`), installer (`install/player-client.sh`), systemd/udev. |
| `addon-packages/` | First-party add-ons (`screentra-camera`, `screentra-esign-bridge`, `screentra-traffic`, `screentra-weather`, `screentra-hall-pass`), trust key (`first-party-trust.json`), and older declarative samples. |
| `addon-host/` | Sandboxed add-on helper (`screentra-addon-host`, `screentra-addon-launch`). Separate Cargo workspace. |
| `migrations/postgres/` | Numbered SQL migrations applied at server start. |
| `tools/` | `test-postgres.sh`, `pack-first-party-addons.sh`, `stamp-player-installer.py`, bundle builders, SQLite import. |
| `tests/` | Python (`pytest tests`), JS (`tests/*.integration.js`), fixtures. |
| `docs/` | Feature docs, `docs/runbooks/`, `docs/protocol/`, `docs/release-notes/`. |
| `iso/` | Appliance ISO (not a supported release path; see `iso/README.md`). |
| `.github/workflows/` | `ci.yml`, `nightly.yml`, `release-server-update.yml`. |

PostgreSQL is the only database (`SIGNAGE_DATABASE_URL`). Durable files live
under `SIGNAGE_DATA_DIR` (see `docs/runbooks/durable-state.md`).

## Branching

- Active development branch: **`release/0.1.22-rc`**.
- Base every PR on `release/0.1.22-rc`. Never push to `main` and never open a
  PR against `main`.
- `v0.1.20` is the latest stable release. `main` changes only when the owner
  publishes a stable release.
- Nightly builds from `main` (`.github/workflows/nightly.yml`) are untested.

## Agent boundaries

Do **not**:

- Merge PRs, create tags or GitHub releases, or run release/nightly publish.
- Deploy to any server, SSH to any device, or run device/hardware tests
  (players, cameras, NFC writers, displays).
- Commit secrets, keys, credentials, databases, client identity, or runtime
  uploads (`.gitignore` already excludes `*.key`, `*.pem`, `.env`).
- Reference or use real school/district data, real student names, or live
  credentials. Use fixtures and invented labels.

Leave signing keys and production secrets out of the tree. Release packing
uses GitHub Actions secrets; local dry runs use throwaway keys
(`tools/stamp-player-installer.py --ephemeral-key --bundle`).

## Migrations

SQL files live in `migrations/postgres/` as `NNNN_name.sql` (zero-padded).
They are **registered in `src/postgres.rs`**: `include_str!` constants plus
the ordered list in `schema_migrations()`. Start-up applies any id missing
from the `schema_migrations` ledger.

On this base the latest registered id is **`0056_printer_color_toggle`**. Always
list `migrations/postgres/` and `schema_migrations()` on the **current** base
before adding one; another PR may have taken the next number.

Rules:

- Additive and backward compatible (new tables/columns/indexes; no drops of
  live data).
- Never edit a migration that has already been applied. Add a new numbered
  file and register it.
- Keep legacy e-sign migrations `0010`–`0013`, `0015`, `0016` unchanged
  (`LEGACY_ESIGN_MIGRATIONS`).
- Describe the migration in the PR and in `CHANGELOG.md` Unreleased.

## Settings

Global settings live in `server_runtime_state` and are documented in
`docs/settings.md`. The **Show Emergency page** toggle
(`show_emergency_page`, migration `0047_show_emergency_page`) defaults off
on a fresh install and on for the first upgrade that introduces the key.

Once a setting has a value, updates must **never** change it. Write a
default only when the key is absent. No later migration, release, restart,
re-seed, settings reset, or installer step may overwrite an existing value.
Tests must cover that an upgrade, restart, or re-seed preserves a user-set
value, both on and off.

Hiding the Emergency page must not stop configured CAP/NWS feeds, webhooks,
active alerts, or player overlays. Emergency APIs stay permission-checked.

## Backward compatibility with older players

Older players' `player-client/scripts/screentra-player-actor.py` **strictly
validates** pending command objects. Players older than `0.1.22-rc.25` accept
only `client_id`, `action`, `payload`, `requested_at`, and `requested_by`.
Unknown fields make the command fail. Current players also accept optional
`command_id` and `expires_at`.

New pending-command fields need **gating** on client version (same pattern as
`client_supports_pending_command_identity` in `src/api.rs`). Do not send a
new field to a player that will reject it.

The temporary legacy `update_client` bridge in `src/api.rs` omits
`command_id` and `expires_at` for players older than `0.1.22-rc.25`. **Remove
that bridge in 0.1.23.**

The office-print PDF gate in `src/printing/jobs.rs` withholds PDF jobs from
players that only understand `png_base64`. Current RC players still report
`0.1.22-rc.N`, so an updated helper claims with `office_print=1`. **Remove
that gate in 0.1.23.** Do not remove it before then.

Layout payloads are ordinary JSON. Older players **ignore unknown widget
properties** (see `docs/show-on-trigger.md`). New layout fields must be
ignorable; they must not be required for older players to keep showing the
layout.

## Secrets

Secrets at rest are sealed with AES-256-GCM wrapping keys under
`SIGNAGE_DATA_DIR` (mode 0600), created on first use. Existing pattern:

- `emergency-webhook.key` (`src/emergency_webhook.rs`)
- `camera-rtsp.key` (`src/camera_rtsp.rs`; override
  `SCREENTRA_CAMERA_RTSP_KEY_FILE`)
- `google-directory.key` (`src/google_directory/`)
- `signing.key` (token signing; `docs/runbooks/token-signing-key.md`)

Never return secrets to the browser or to players after save. Never log them.
Public and player layout reads omit RTSP URL, username, and password.
Webhook secrets are shown only at create or rotate.

A new key file must be documented in the feature docs, `CHANGELOG.md`, and
`docs/runbooks/durable-state.md` so operators add it to backups. A restored
database without the wrapping key cannot open the sealed values.

## Testing and CI

CI is `.github/workflows/ci.yml`. Match those commands. Stamp the player
installer first when tests read it:

```bash
python3 tools/stamp-player-installer.py
python3 tools/stamp-player-installer.py --ephemeral-key --bundle
```

Rust (needs PostgreSQL; `tools/test-postgres.sh` starts a throwaway cluster
unless `TEST_DATABASE_URL` is set):

```bash
cargo build --locked --all-targets
tools/test-postgres.sh cargo test --locked --bin screentra-cast
tools/test-postgres.sh cargo test --locked --bin screentra-cast <filter>
TEST_PG_TLS=1 TEST_PG_TLS_REQUIRED=1 TEST_PG_PORT=55433 tools/test-postgres.sh cargo test --locked --bin screentra-cast db_tls
cargo test --locked --manifest-path addon-host/Cargo.toml
cargo clippy --locked --all-targets -- -D clippy::correctness
```

Audit (install `cargo-audit` if needed):

```bash
cargo audit
cargo audit --file addon-host/Cargo.lock
cargo audit --file addon-packages/screentra-weather/provider/Cargo.lock
cargo audit --file addon-packages/screentra-traffic/provider/Cargo.lock
```

Python and JavaScript:

```bash
python3 -m pytest -q tests
python3 tests/client-update-signature.integration.py
python3 -m pytest -q -rs iso/tests
for t in tests/*.integration.js; do timeout 120 node "$t"; done
```

Also used locally: `python3 -B -m py_compile tools/*.py player-client/scripts/*.py iso/tests/*.py`.

Rules:

- Tests must not hardcode dates that can expire. Compute timestamps from now
  (`Utc::now()`, `datetime.now()`, `Date.now()`).
- Known flake:
  `pg_notify::tests::notify_invalidate_reaches_listener_and_clears_scoped_and_full_cache`
  in `src/pg_notify.rs`. Re-run that test before treating a failure as a
  regression.
- When changing static JS/CSS, bump the `?v=` cache-bust keys in the HTML
  that loads those files (`static/index.html`, `static/player.html`,
  `static/preview.html`, and related pages). Integration tests assert those
  markers.
- When adding or changing widget properties, update inspector registration
  (`static/js/inspector-schema.js`) so
  `tests/inspector-coverage.integration.js` still passes.

## Add-ons

First-party add-ons stay at the **crate version** (`0.1.22` on this branch):
`screentra.camera`, `screentra.esign-bridge`, `screentra.traffic`,
`screentra.weather`, `screentra.hall-pass`. Manifests live under
`addon-packages/<name>/package/manifest.json`. `max_server_version` is
exclusive and must accept the current server version.

Pack/sign/verify for a release:

```bash
bash tools/pack-first-party-addons.sh pack <screentra-addon-binary> <signing-key> <out-dir>
bash tools/pack-first-party-addons.sh verify <screentra-addon-binary> <dir>
```

Do not commit signing keys or packed `.scpkg` files. New add-ons ship
**disabled by default**. Seeded packages in `src/addon_pkg/store.rs`
`SEED_DISABLED` today: `screentra.esign-bridge`, `screentra.hall-pass`.
An administrator enables them under System → Add-ons.

## Pull request conventions

- Target `release/0.1.22-rc`. Keep the change scoped.
- Update `CHANGELOG.md` under **Unreleased**.
- UI changes: include screenshots.
- Describe backward compatibility (older players, pending-command fields,
  layout JSON) and any new migration id.
- Report the test commands you ran and their results.
- Do not bump `release-tag.txt` unless the owner asked for a release cut.

## Release process (owner only; reference)

Agents do not cut releases. When the owner does:

1. Bump `release-tag.txt`, `CHANGELOG.md`, `README.md`, and add
   `docs/release-notes/YYYY-MM-DD-<version>.md`.
2. First-party add-on manifests stay on the crate version unless the crate
   version itself changes.
3. Publish the GitHub release. RC tags use `--prerelease --latest=false` so
   `v0.1.20` remains Latest.
4. Publishing the release runs `.github/workflows/release-server-update.yml`,
   which re-runs CI, checks `release-tag.txt` against the tag, packs signed
   first-party add-ons, stamps and signs the player installer, and uploads
   the signed server update bundle.

Stable releases are the only time `main` should move.

## Product wording

Call the product **digital signage**. Emergencies stay on phones, radios, and
PA. Hall pass is non-emergency student hallway traffic.
