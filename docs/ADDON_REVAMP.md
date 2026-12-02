# Add-on revamp

Goal: a slim, reliable core ("backbone") where Weather, Traffic and RTSP/camera
become isolated first-party add-ons, with a safe and powerful add-on system for
third parties. This file tracks what is done; the full design is the owner's
`ADDON_DESIGN.md` (Rev 2).

Decisions: WASM provider runtime (later phase); the template engine stays an SDK
shared by the weather/traffic add-ons plus a cross-add-on calendar channel;
contract-only scaffolding is deleted now with compatibility shims kept for two
releases; first-party add-ons are **bundled with the core release and pinned to it**.

## Phase 0 (this branch): safety net, cleanup, extension points

No product behavior changed. Weather, traffic and camera still run in-core.

### Safety net
Golden/characterization tests (offline, canned upstream data) for weather,
traffic and RTSP/camera live in `src/golden.rs`, `src/api/characterization.rs`,
`src/traffic/characterization.rs`, `tests/test_camera_player_golden.py`,
`tests/widget-render-golden.integration.js` and `tests/golden/*.json`.
Regenerate a golden only on purpose: `GOLDEN_UPDATE=1 cargo test`.

### Removed (it never ran; `EXECUTION_ENABLED` was always `false`)
- Trusted-service staging, runtime registry and the rootless-OCI supervisor
  (`trusted_service_runtime.rs`, `trusted_service_oci.rs`, their API handlers).
- Unused trusted-service database gateways, audit sinks and AppState factories.
- `addon_capabilities.rs`: execution plans, OCI launch specs and host-API
  contracts; `trusted_service_gateway.rs`: the Unix-socket server.
- 20 evidence-only player-client Python scripts and 22 tests/fixtures (STT /
  local-AI / capability-admission / supervisor planning).
- Design-only documents moved to `docs/archive/`.

### Kept on purpose
Manifest validators, the declarative and signed-package install path, execution
approvals (store, records, step-up), the gateway frame codec/session guards, the
credentials ledger and database contract types, the four admission scripts that
are embedded in the signed player installer, and every DB table/migration.

### Compatibility shims (remove no earlier than two releases from now)
`/api/addons/trusted-service/*` routes stay admin-only: list routes return `[]`,
stage/approve/disable/delete return `410 Gone` with a "not available" message;
deleting an add-on still removes legacy `trusted-services/` and
`trusted-service-runtime/` data directories.

### New extension points (no behavior change)
- `src/widget_registry.rs`: registry of built-in widget types (wire strings are
  never renamed), legacy alias resolution (`checkboxlist` → `checkbox-list`), and
  a marker for which types will be owned by a first-party add-on.
  `Database::widget_type_from_db_str` now delegates to it.
- `GET /api/addons/{addon_id}/data/{channel}`: generic add-on data endpoint
  scaffold; the channel table is empty, so it answers 404.
- `ScreentraWidgetRegistry` in `static/js/player.js`: generic widget slot used
  for widget types the core renderer does not know; empty by default. The cached
  player embedded in the signed installer is untouched (it can only be changed by
  a re-signed installer release).

### Not done / left deliberately
- The 29 `--postgres-*-smoke` command-line modes in `main.rs` remain (they are
  the only integration probes of the Postgres backend and connect to the
  configured database when run).
- Client-service API/actor/dashboard path and its installer-embedded scripts.

## Phase 1 (branch `addon-revamp/phase1`): package format v2, trust store v2, audit, CLI, offline seeding

Still no extraction of weather/traffic/camera and **no behavior change for existing
add-ons**: v1 declarative manifests, the `openssl`-verified v1 signed client
packages and the signed player installer are untouched. Everything new is additive
and reachable only through new code paths (`/api/addons/_v2/*`, the
`screentra-addon` tool, and the opt-in seeding flag).

### Package format v2 (`.scpkg`)
A gzip-compressed tar with `manifest.json` (schema 2), `manifest.sig` and the files
the manifest lists. The manifest carries `files: {path: "sha256:<hex>"}` for every
shipped file; the signature covers the exact manifest bytes, so it transitively
covers every byte of every file (no unlisted file and no missing file is accepted).

* `manifest.sig` is JSON `{key_id, alg: "ed25519", sig (base64), signed_at}`.
* Reading is in memory under hard limits (64 MiB compressed / uncompressed, 32 MiB per
  file, 2,064 entries, 256 KiB manifest) and rejects absolute paths, `..`, backslashes,
  control characters, drive letters, duplicate names, case-folding collisions,
  file/directory clashes, symlinks, hard links and special files before anything is
  trusted. Directories are tolerated but ignored.
* Packing is deterministic (sorted paths, zero mtime/owner, mode 0644).
* Unknown manifest fields are rejected; ids are `[a-z0-9.-]`, <= 64 chars; versions are strict SemVer
  (pre-releases such as `0.1.5-rc.3` order correctly); capabilities must be from the known vocabulary.
* Signatures use Ed25519 through `ring`, which is already in the dependency tree (via rustls); no
  `openssl` process is spawned for v2 and no new crate was added. (`ring` is not pure Rust; no
  pure-Rust Ed25519 crate was in `Cargo.lock`.)

### Trust store v2
`/etc/screentra-cast/addon-trust.d/` (override `SCREENTRA_CAST_ADDON_TRUST_DIR`):
`trust.json` (keys), optional `revoked.json` + `revoked.sig`.

* Each key: `id` (`ed25519:<16 hex of SHA-256(pubkey)>`), label, **tier**
  (`first_party` / `local` / `third_party`), `allowed_id_prefixes` (`p` allows `p` and `p.*`; `*` only for
  first-party/local), validity window, optional capability ceiling, `can_sign_revocations`.
* The `screentra.*` id namespace is reserved for first-party keys regardless of a key's prefixes.
* The v1 global key (`addon-signing.pub`) is **migrated in memory** as a **`local`-tier** key scoped to `*`
  (`legacy: true`; owner decision, it was first-party in the first Phase 1 cut); nothing on disk is rewritten.
  Consequences: it still verifies packages for ordinary ids (so existing signed add-ons keep working), but it
  can never sign the reserved `screentra.*` namespace, never sign revocation lists, is refused by offline
  seeding (`tier_not_allowed`), and does not earn first-party auto-update grants (an update needs approval).
  The v1 install path does not consult the v2 trust store at all, so v1 behavior is unchanged. A key listed in
  `trust.json` wins over the migrated entry, so an administrator can promote it explicitly.
* **Revocations**: signed by a key with `can_sign_revocations`; can revoke key ids, `(id, version)` pairs and
  package digests, and set hard per-add-on minimum versions that "allow downgrade" cannot bypass. A list
  cannot revoke its own signer. A present-but-invalid, unsigned or half-present list makes the store fail to
  load (fail closed). Each node remembers the highest serial it accepted; an older list is refused.
* Trust files must not be world-writable; symlinks are refused.
* **Compatibility**: `compat.min_server_version` / `max_server_version` (exclusive) are enforced with real
  SemVer comparison at install; `min_client_version` is recorded for per-client enforcement later.
* **Anti-rollback**: each node keeps a per-add-on high-water mark (`.trust-state.json`); installing a lower
  version needs an explicit `allow_downgrade` (audited as `addon.downgrade`) and never lowers the mark;
  removing an add-on keeps the mark. **Retention**: the current plus one last-known-good version; rollback
  re-verifies the stored files against the *current* trust store and revocations first.
* **Grants**: seeded packages get a `seed` grant; an administrator "enable" creates an `admin` grant unless the
  package requests hardware/model/service access (camera, microphone, speaker, local inference, service
  component), which is refused until an execution approval exists (Phase 2+). First-party updates by the same
  key that request nothing new keep their grant (`auto_update`); anything else needs approval again.

No database change was needed: v2 state is file-based beside the existing add-on directories
(`<data>/addons-v2/`). No migration was added, and nothing touches the PostgreSQL schema.

### Audit
Audit events (`actor`/`role` from the session, no secrets or file contents):
`addon.install`, `addon.update`, `addon.downgrade`, `addon.enable`, `addon.disable`, `addon.remove`,
`addon.rollback`, `addon.revoked`, and `addon.install.rejected` (with a stable `code=` such as
`bad_signature`, `unknown_key`, `revoked_key`, `key_expired`, `digest_mismatch`, `prefix_not_allowed`,
`downgrade`). Failures are audited too. The existing v1 install/update/enable/disable/delete and package
upload handlers now emit the same events (the review's audit gaps); the response behavior of those handlers is
unchanged and an audit write failure is logged, never turned into an error.

### API (admin only)
`GET /api/addons/_v2`, `GET /api/addons/_v2/trust` (public data only), `POST /api/addons/_v2/package[?allow_downgrade=true]`
(multipart, one file), `POST /api/addons/_v2/{id}/enable|disable|rollback`, `DELETE /api/addons/_v2/{id}`.
`_v2` cannot be an add-on id, so these routes cannot shadow v1 routes. Package contents are never executed.

### `screentra-addon` tool
A second binary built from the same verifier module (`src/bin/screentra-addon.rs`; tested through the server's
own test run): `keygen [--local]`, `trust-entry`, `trust-add`, `validate`, `pack [--key]`, `sign`, `verify`,
`revoke`. Private keys are written mode 0600 (never overwritten) and refused if group/world readable.
Dev-only workflow: `screentra-addon keygen --local` creates a `local`-tier key under
`~/.config/screentra-addon/dev` and prints the trust entry; it is never installed into a server's trust store
automatically.

### Offline seeding (default OFF)
First-party signed packages bundled with a release (`<install dir>/addon-seed/*.scpkg`, override
`SCREENTRA_CAST_ADDON_SEED_DIR`) are installed at start-up with a pre-approved grant, **only when
`SCREENTRA_CAST_ADDON_SEED=1`**. When off, nothing is read or created. Rules: first-party keys only; same
verifier/trust/revocation checks; an add-on already installed at the same or a newer version is skipped; an
add-on an administrator removed is not re-seeded (ledger in `.trust-state.json`); an older bundle never
downgrades; an administrator's disable survives upgrades; one bad bundle never blocks the others or start-up.
Tested with a checked-in fixture package and trust store (`tests/fixtures/addon-seed/`). The package tests
clean up their temp directories (`TempDir`/`TestStore` drop guards in `addon_pkg/testkit.rs`).

### Deferred (and why)
* Enforcing `min_server_version`/`min_client_version` for **v1** manifests: owner decision is **do not
  enforce**; v1 behavior stays exactly as it was (no warning or audit note was added either).
* "Old version keeps running until approval" on updates (no runtime consumes v2 packages yet; an update that
  needs re-approval simply has no grant and is not active).
* Server-signed grant bundles, per-client scoping, and execution approvals for high-risk v2 packages (Phase 2).
* Pushing trust/revocation updates to players (players still use their signed installer path).
* A dashboard UI for v2 packages (API only for now).
* Wiring revocation reconciliation into a timer; it runs at start-up (when seeding is on) and before every v2
  mutation.
