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

## Next
Phase 1: package/trust v2 and offline seeding; then the isolation runtime, then
extract Weather, Traffic, RTSP/camera one at a time (see the design doc).
