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

### Removed later (fix/audit-hardening)
The gateway frame codec/session guards, the credentials ledger and the database
contract types (`trusted_service_gateway.rs`, `trusted_service_credentials.rs`,
`trusted_service_database.rs`, 2,701 lines) were only reached from their own
tests; they are deleted. Recover them from git history if execution is ever built.

### Kept on purpose
Manifest validators, the declarative and signed-package install path, execution
approvals (store, records, step-up), the four admission scripts that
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

## Phase 2a (branch `addon-revamp/phase2`): sandboxed widget tier

Everything here is **default OFF**: it only exists when `SCREENTRA_CAST_ADDON_WIDGETS=1` is set. With the flag
off the new routes answer 404 without touching disk (the runtime is built lazily, once, only if the flag is
set), built-in widgets and v1 add-ons behave exactly as before (the existing `/api/addons/{id}/data/{channel}`
scaffold still answers its old 404/400). Not wired into the dashboard editor or `player.js` yet (see Deferred).

### What a widget is
A widget component of a verified v2 package (`components: [{type: "widget", entry: "web/index.html"}]`). Its
signed HTML/JS/CSS run in `<iframe sandbox="allow-scripts">` — an opaque ("null") origin: no cookies, no
storage, no DOM access to the host page, no top navigation, no popups, no forms, no modals, no downloads, and
no `allow=` features (camera, microphone, geolocation… are never delegated to widget JS). The widget has **no
network**. Its only I/O is a versioned (`host_api` "1") `postMessage` bridge to the host shell
(`static/js/addon-widget-host.js`; reference client `static/js/addon-widget-sdk.js`).

### Threat model
Assume the widget code is hostile (a compromised or malicious but *validly signed* add-on, or a bug) and that
a signature only proves who published it. Goals: it cannot reach the host page, other add-ons, the player's or
dashboard's credentials, the LAN, or the internet except through destinations its signed manifest declared
and the admin granted; it cannot exhaust CPU/memory/bandwidth of the host or the upstream; an admin or a
revocation can stop it quickly. Non-goals in 2a: protection from a widget burning CPU inside its own frame
(only a heartbeat watchdog + reload/disable), side channels, and pixel-level UI deception.

### What is enforced where
| Property | Enforced by |
|---|---|
| Only signed, installed, enabled, granted, non-revoked code is served | `addon_runtime::assets` — **every** request re-checks: store state (enabled, grant covers the installed `package_sha256`), live trust re-verification (signature, key tier/prefix, key/version/package revocations, hard floor — `TrustStore::check_installed`), manifest digest = URL digest. Failure → 410/404, no bytes |
| Content integrity | Each file is read and its SHA-256 compared with the signed manifest on every read; symlinks/non-regular files refused; only paths listed in the signed manifest can be named (traversal, `%2e%2e`, NUL, backslashes → 404) |
| Isolation of packages | URL is `/addon-assets/{id}/{manifest_sha256}/{path}`; path resolution is inside that package/version directory only |
| Caching | HTML `no-cache` (revalidated, so a disable takes effect on next load); other files `public, max-age=31536000, immutable` (URL contains the manifest digest); ETag = file digest; 304 only after the active checks |
| No network, no escape | `Content-Security-Policy: sandbox allow-scripts; default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src/frame-src/child-src/worker-src/object-src/manifest-src/media-src/base-uri/form-action 'none'; frame-ancestors 'self'` + `Permissions-Policy` with every feature `()` + `nosniff`, `no-referrer`, `X-Frame-Options: SAMEORIGIN`, CORS `*` (module scripts from an opaque origin). The app-wide `csp_layer` no longer overwrites a CSP a handler already set (no existing handler sets one) |
| Host API hygiene | Host shell: ignores messages from any window other than the frame's, kills on a non-`null` origin; strict envelope (`v,type,id,payload` only; plain objects only; ≤16 KiB; fixed type list; id charset; no prototype tricks); token bucket 20 msg/s (burst 40), logs 5/s; strikes (20 in 10 s) unload; ≤4 requests in flight, ≤4 subscriptions, interval 5 s–1 h; params validated against the descriptor; delivered payload ≤256 KiB; second `load` of the frame = navigation attempt → unload; 10 s ready timeout, 5 s heartbeat watchdog, ≤3 reloads then fallback; status poll every 30 s unloads on 404/410/503/digest change |
| Data only via declared channels | Manifest `network_egress` params `channels:[{name,url,params,secret,cache_s,min_interval_s,max_bytes,content_types,redirects}]` and `host_api_read` `channels:[{name,provider,channel}]`; validated by `addon_pkg::channels` **at pack/install time** (additive change to Phase 1 `PackageManifest::validate`): https only, literal fixed host, ports 443/8443, no IP-literal/local hosts, no userinfo/fragment, placeholders only in path/query, typed bounded params, secret *slots* with fixed placement (`header:`/`query:`/`bearer`/`basic`) |
| Gateway (`/api/addons/{id}/data/{channel}`, authenticated) | Order: active → channel declared → capability in the grant → params → per-add-on 120 req/min → fresh cache → per-channel min interval → fetch → payload ≤256 KiB → cache. Failures are served stale (≤1 h, marked `stale`) when possible. Cache is bounded (256 entries / 8 MiB) |
| SSRF-safe fetcher (`addon_runtime::net`) | https only; host and port must equal the declaration; the host resolves DNS itself and **any** non-public address (existing `disallowed_proxy_ip` plus NAT64, 6to4/Teredo-embedded, documentation, site-local, benchmarking, multicast, v4-mapped…) rejects the whole lookup; the connection is pinned to the validated IP (`reqwest.resolve`, `no_proxy`, `https_only`) so DNS rebinding cannot win between check and connect; redirects off or same-host ≤3 hops, each re-validated and re-resolved; size/time/content-type/status caps |
| Secrets | `<data>/addon-secrets/<addon-id>/<slot>` (0600, no symlinks, ≤4 KiB, no control chars), injected by the host only on the first hop; never in the descriptor, init message or logs; any echo of the secret in an upstream body is redacted before it reaches the widget. No write API yet (admin places the file) |
| Kill switches | per-widget unload on disable/revoke/update (status poll + 410 from gateway), per-add-on admin disable (Phase 1 API), and global `addons.disabled` file (`/etc/screentra-cast/addons.disabled`, env `SCREENTRA_CAST_ADDONS_DISABLED_FILE`) which makes every runtime route 503 |
| Cross-add-on data | `host_api_read` channel `calendar` is a **stub**: declaration + permission check are real, the provider registry is empty so it answers 501 `provider_unavailable` (**made real in 2b**, see below) |

New routes (flag on): `GET /addon-assets/{id}/{digest}/{*path}` (unauthenticated by necessity — an opaque-origin
iframe cannot carry credentials; the URL is content-addressed and gated by the checks above, and it serves
only signed public widget files), `GET /api/addons/{id}/widget` (descriptor: components, channel names and
grant state — no hosts, no secret slots; authenticated).

### Tests
* Rust (`src/addon_runtime/tests.rs`, `src/addon_pkg/channels.rs`): header/CSP/Permissions-Policy table,
  traversal incl. through a router, disabled/removed/updated/revoked (key, version, package, floor, signed
  revocation list)/tampered/symlinked/forged/ungranted packages, kill file, descriptor leak check, IP policy table,
  fetcher (URL tricks, private addresses, rebinding, redirects incl. to private IPs, secrets on first hop only,
  size/type limits), gateway (declaration, grant, params, SSRF end to end, rate/interval, stale, secrets, calendar
  stub), flag-off behavior, the checked-in signed fixture package (`tests/fixtures/addon-widget/`).
* JS (`tests/addon-widget-host.integration.js`, plain node + fake DOM and clock): sandbox attributes, frame URL
  validation, foreign window/origin, handshake, request validation, flooding, oversized/malformed/hostile
  messages (`__proto__`, cycles, wrong types), caps, watchdog, navigation, kill switch, SDK sanity.
* **Not testable on the box (no browser):** that Chromium really honours `sandbox`/CSP/Permissions-Policy as intended
  — notably `script-src 'self'` and module loading inside an opaque-origin sandboxed frame, and that
  `window.top`/`parent` access, `fetch`/XHR/WebSocket/dynamic `import`, form submission and top navigation are
  blocked. The tests assert the headers and attributes that produce those behaviors. **Verify in a real
  player/Chromium before enabling the flag anywhere.**

### Decisions / residual risks (please review)
1. **Hardware grants never relax the Permissions-Policy** (design 3.1: hardware is never given to widget JS), so
   a granted `camera_capture` has no effect on a widget frame. Camera features need the provider path (2b/2c).
2. **Navigation exfiltration**: CSP `navigate-to` no longer exists, so a widget could navigate its own frame
   (e.g. to `https://evil/?data=…`) to leak data it legitimately holds (props/channel data). The shell unloads
   the frame on a second `load`, but cannot stop the first request. Mitigations: sandbox blocks top navigation;
   the widget only holds data it was granted. Do not grant sensitive channels to untrusted publishers.
3. Gateway auth is the existing dashboard/admin session. **Players do not yet have per-client credentials for
   it**, so widgets only run in the dashboard preview path until per-client scoping lands.
4. Channel validation was added to `PackageManifest::validate` (Phase 1 behavior change, additive: a manifest
   with a malformed `channels` list is now rejected at pack/install time; manifests without it are unaffected).
5. Unauthenticated asset route: anyone who can reach the server and knows an add-on id + manifest digest can
   read its (signed, public) files; they are not secret by design.
6. The status poll is 30 s, so a disable reaches an already-running widget within ≤30 s (HTML is revalidated on
   every reload; the gateway answers 410 immediately).

### Deferred
* **2b**: WASM provider host (capability-scoped host functions, fuel/memory limits, provider registry — the
  calendar stub gets a real provider here).
* **2c**: process supervisor for ffmpeg/RTSP-class components (cgroup/rlimit/timeouts, restart policy).
* Server-signed grant bundles and per-client scoping; per-client credentials for the gateway; the player.js hook
  for the cached player path; dashboard editor integration/preview page; secrets admin write API; step-up
  approval for high-risk packages; a `mountAll` placeholder scanner.

## Phase 2b (branch `addon-revamp/phase2b`): WASM provider host

Default **OFF**, behind a second flag: `SCREENTRA_CAST_ADDON_PROVIDERS=1` (it also needs
`SCREENTRA_CAST_ADDON_WIDGETS=1`, because providers are reached through the widget data gateway). With the flag
off nothing is spawned, no helper binary is looked for, and a `widget_provide` channel answers 501
`providers_disabled`. The helper binary path is `SCREENTRA_CAST_ADDON_HOST_BIN` (default: `screentra-addon-host`
next to the server executable).

### Design check (done before any provider code)
**Runtime choice: [wasmi](https://github.com/wasmi-labs/wasmi) 2.0.x (pure-Rust interpreter), not wasmtime.**

| | wasmi 2.0.5 | wasmtime 51 (cranelift) |
|---|---|---|
| Execution | interpreter, no generated machine code | JIT: needs W^X executable memory, a much larger attack surface in the runtime itself |
| Fuel metering | built in (`consume_fuel`, deterministic) | built in, plus epoch interruption |
| Memory/table/instance limits | `StoreLimits` (`ResourceLimiter`) | same |
| Wall-clock interruption | not needed in the engine: the helper is a process, the supervisor kills it | epoch interruption |
| Ambient authority | none (WASI is simply not linked; the only imports are ours) | none unless WASI linked |
| Dependency closure of the helper | **15 normal crates** | ≈190 crates (≈56 even without the compiler) |
| Release binary (LTO, `opt-level=z`, strip, abort) | **1.2 MB** | several MB (estimate from crate count; not built) |
| Cold release build on the 2-core VM | **27 s** (measured) | minutes (estimate) |
| Speed | 10–50× slower than a JIT — irrelevant for "fetch JSON, reshape, publish" providers capped at 20 M instructions | faster |

Speed is not a goal for providers (they glue data; heavy media work is the 2c process tier), and the strongest
property we can buy cheaply is "no JIT in a process that handles hostile code". Security record of both is good;
wasmi's smaller trusted code base and no-JIT design won. One finding to keep: wasmi's default *tail-call dispatch*
uses native stack per executed instruction and blew a 6 MiB thread stack on a plain infinite loop under fuel
metering — the helper builds wasmi with the `portable-dispatch` feature (default features off) and has a
regression test.

**Slim core.** The runtime is **not linked into the server**. It is a separate package, `addon-host/`, with its own
lockfile and an empty `[workspace]` table, producing the binary `screentra-addon-host`. The main crate's
`Cargo.lock` and dependency list are unchanged; its release binary went from 27,805,336 bytes (Phase 1) to 28,218,512 bytes
(+0.41 MB, +1.5%), and that delta is *all* server-side 2a+2b code (gateway, fetcher, supervisor, bus), none of it WASM runtime. The wire protocol file
(`addon-host/src/protocol.rs`) is shared by `#[path]` include so server and helper cannot drift. The wasm crates are
not in the box's offline cargo cache, but crates.io is reachable: the helper builds with network access (separate
`CARGO_HOME`); `cargo vendor` is the offline option if the owner wants a fully hermetic build.

**Process model (the owner's earlier decision: "WASM providers in a sandboxed helper").** One helper process per
(add-on, package digest, component), spawned on demand with a cleared environment, working directory `/` and only
stdin/stdout (length-prefixed frames, JSON ≤1 MiB, module bytes ≤8 MiB). The helper confines *itself* before it
reads anything: closes every inherited descriptor, `PR_SET_NO_NEW_PRIVS`, non-dumpable, `unshare(CLONE_NEWUSER |
CLONE_NEWNET)` then drops every capability (an empty network namespace: no interface, not even loopback to the
host), and rlimits `AS` (768 MiB), `CPU` (300 s), `NOFILE` (16), `NPROC` 0, `FSIZE`/`CORE`/`MEMLOCK` 0. The
server then **re-reads `/proc/<pid>/limits`** and refuses a helper whose kernel-reported limits differ from what
it asked for. Unprivileged user namespaces work for the service user on the VM; where they do not, the helper
runs without a private netns (logged; `require_netns` makes it fatal). **seccomp is not applied**: no crate for
it is in the dependency tree and the brief forbids adding one for this; documented as residual risk 2 below.

### Provider ABI v1 (`screentra_host_v1`)
The module exports `memory`, `abi_version() -> 1`, `alloc(len) -> ptr`, optional `reset()`, and
`provide(ptr, len) -> i64` (packed `ptr << 32 | len`; request and response are JSON in linear memory). Imports are
limited to module `screentra_host_v1`: `host_log(level, ptr, len)`, `host_now() -> i64` (whole seconds only — no
high-resolution clock), `host_fetch(ptr, len) -> i64`, `host_publish(ptr, len) -> i64`. Anything else imported
(WASI, `env`, unknown names) fails the load; start functions are disabled; no filesystem, environment, randomness
or sockets exist. Limits per call: fuel 20 M (reset every call), memory 16 MiB (`StoreLimits`), stack 256 KiB /
recursion 512, ≤4 fetches, ≤4 publishes, ≤16 log lines, response ≤256 KiB (helper clamps: memory ≤64 MiB, fuel
≤500 M, response ≤1 MiB, whatever the server asks).

* `host_fetch({channel, params})` is answered **by the server, through the existing 2a gateway path** for a
  `network_egress` channel *of the same package*: declaration + grant checked, parameters validated, SSRF-safe
  pinned fetch, byte/time/interval/content-type limits, secrets injected host-side and scrubbed from the body. A
  provider can therefore reach exactly the hosts its signed manifest declared and the admin granted — nothing else.
* `host_publish({channel, value})` writes to the in-memory bus (below), only for `events_publish` channels the
  package declared and was granted.

### Manifest additions (parsed at pack/install time, like 2a channels)
* component `{"type":"provider","id":"quote","entry":"wasm/provider.wasm"}` (entry must be a listed `.wasm`);
* capability `widget_provide`: `channels:[{name, component, params, cache_s, min_interval_s}]` — a data channel
  answered by the named provider component of the *same* package (new `provider` channel kind in the gateway);
* capability `events_publish`: `channels:[{name, max_bytes, min_interval_s, allow:[add-on ids]}]` — what the add-on
  may publish and which add-ons may read it. There is no wildcard.

### Cross-add-on channels (the 2a `calendar` stub made real, minimally)
A reader declares `host_api_read` `channels:[{name, provider:<publisher id>, channel}]`. A read succeeds only if
**both** sides check out *at read time*: reader active + declared + granted `host_api_read`; publisher active (live
trust re-check as for any load) + granted `events_publish` + declares the channel + lists the reader in `allow`.
Every refusal on the publisher side is the same `503 publisher_unavailable` so a reader cannot probe what a
publisher offers others. The store is in-memory last-value only: ≤128 entries, each ≤ the channel's `max_bytes`
(≤256 KiB), publish interval enforced, and a value is bound to the publisher's manifest digest (an updated package
never serves its predecessor's data). Nothing is persisted.

### Supervision
Calls to one provider are serialised. A call's *compute* time (waiting for host answers is not charged) is capped at
5 s and the whole call at 30 s; on expiry the helper is **killed**. After any failure the helper is discarded; ≥3
failures (crash, timeout, limit, bad output, bad module, sandbox refusal) in 5 minutes open a circuit breaker for 2
minutes (`503 provider_disabled`) so a hostile provider cannot make the server respawn it in a loop. Helpers are
recycled after 1000 calls or 10 minutes, exit on their own after 60 s idle (and on stdin EOF, so a server crash
leaves no orphans), and at most 4 run at once. Errors reaching the widget are stable codes only
(`provider_timeout`, `provider_limit`, `provider_bad_output`, `provider_invalid`, `provider_failed`,
`provider_disabled`, `provider_sandbox_unavailable`, `provider_unavailable`) — no guest text, paths or addresses.

### What is enforced where (2b)
| Property | Enforced by |
|---|---|
| Runtime not in the server | separate package `addon-host/`; server `Cargo.lock`/deps untouched; helper = 15 crates, 1.2 MB |
| Only verified code runs | `AddonLoader::load_active` on **every** provider call (enabled, grant covers the digest, live trust re-check, revocations); the module is read through `read_asset` (digest-verified against the signed manifest) and sent to the helper per spawn |
| No ambient authority | module imports limited to `screentra_host_v1`; WASI/`env`/unknown imports fail the load; start function disabled; no FS/env/sockets/randomness/high-res clock |
| Compute limits | fuel 20 M/call, memory 16 MiB, stack 256 KiB, recursion 512, response ≤256 KiB, ≤4 fetches, ≤4 publishes, ≤16 logs (helper clamps whatever the server asks); wall-clock 5 s compute / 30 s total then SIGKILL |
| OS confinement of the helper | self-applied before the first read: closed fds, `no_new_privs`, non-dumpable, empty user+net namespace with all capabilities dropped, rlimits AS/CPU/NOFILE, NPROC 0, FSIZE/CORE/MEMLOCK 0; **verified by the server from `/proc/<pid>/limits`** (mismatch → refuse); env cleared, cwd `/`, stdio pipes only |
| Network only via declared channels | `host_fetch` → same-package `network_egress` channel → the 2a gateway/SSRF fetcher; the helper has no usable network of its own |
| Cross-add-on reads | both sides re-checked per read; no wildcard `allow`; indistinguishable refusals; value bound to the publisher's digest; ≤128 channels, per-channel size/interval |
| Abuse containment | calls serialised per provider; failed helper discarded; circuit breaker (3 failures/5 min → 2 min cooldown); ≤4 helpers; recycle after 1000 calls/10 min; idle exit 60 s; stdin EOF exit (no orphans after a server crash); gateway cache + min-interval + 120 req/min per add-on in front of it (a provider's own fetches are not counted again, but each call is capped at 4 and each channel keeps its interval) |
| Kill switches | per-add-on disable/revoke → next call 410 before any helper is touched (idle helper exits within 60 s; `ProviderHost::stop_addon` kills at once — not yet wired to the admin API); global `addons.disabled` file still 503s every route; `SCREENTRA_CAST_ADDON_PROVIDERS` unset = nothing runs |

### Tests (2b)
* Helper (`addon-host`, `cargo test`, 26): engine unit tests on hand-written hostile modules (infinite loop/fuel,
  native-stack regression, memory bomb, `memory.grow` past the limit, huge/malformed output, bad pointers, traps,
  WASI/unknown imports, start function, fetch/publish/log flooding, wrong ABI) and process-level tests (limits read from
  `/proc/<pid>/limits`, `NoNewPrivs`, empty `CapEff`, own netns, CPU-rlimit kill, address-space bomb, idle/EOF exit,
  protocol abuse: oversized/unknown/garbage frames, wrong host_result) + a check that checked-in `.wasm` equals its `.wat`.
* Server (`src/addon_runtime/provider_tests.rs` + `channels.rs`, 20): declaration parsing and rejection table,
  manifest cross-validation, bus limits and digest binding, `/proc` limit parser, flag-off/501, missing helper,
  crashing/silent/garbage helpers + circuit breaker, a helper with the wrong kernel limits refused, **end to end with the real
  helper** (`e2e_*`, need `SCREENTRA_CAST_ADDON_HOST_BIN`; skipped loudly otherwise): the checked-in signed fixture package,
  cross-add-on permissions in both directions (reader grant, publisher grant, `allow`, disabled publisher, stranger, updated
  publisher), infinite loop killed by fuel and by wall clock + breaker, trap/memory bomb/huge/malformed/bad pointer/WASI
  import, fetch to undeclared channel/private IP/link-local metadata address/oversized body/flood, revoked key (live)/disabled/
  removed, OS limits visible in `/proc`, killed helper replaced, rate limiting, concurrency.
* JS: `tests/addon-widget-host.integration.js` extended for the init/heartbeat diagnostics (below).

### Step-3 follow-ups
* **`init` / `heartbeat` missing from the host event log — by design, not a bug.** `init` is a host→widget message
  (the host never receives it) and `heartbeat` only refreshes the watchdog timestamp; the host only ever emitted
  `ready`, `log`, `resize`, `reload`, `degraded`, `unloaded`. The hello-widget's SDK does send both (`init` is received
  — it logs "initialised" — and `heartbeat` every 2 s). To make the handshake visible the host now also emits `init`
  (after `ready`, when it sends it) and a single `heartbeat {first:true}` per load; later heartbeats stay silent to avoid
  flooding. A widget that never heartbeats is handled as documented: the 5 s watchdog reloads it (event `reload` with
  reason `no heartbeat`) up to 3 times, then emits `degraded` and replaces it with the fallback; now covered by a test.
* **Permissions-Policy**: removed `ambient-light-sensor`, `battery`, `bluetooth`, `document-domain`, `web-share`
  (not recognised by Chrome → console noise, no protection). All 25 remaining recognised features stay `()`; the test
  asserts the unknown names are gone and every entry is denied.

### Decisions / residual risks (please review)
1. **WASM providers are not classed "high risk"** (`is_high_risk` unchanged): a provider can only compute and use
   declared network channels. If you want an explicit approval step for any package that ships code, it is one line.
2. **No seccomp.** No seccomp crate is in the dependency tree and none was added. The helper is confined by user+net
   namespaces, dropped capabilities, `no_new_privs` and rlimits instead; a wasmi escape would run as the service user
   *inside an empty netns with no capabilities and no ability to fork*, but with the file permissions of that user.
   Adding a seccomp allow-list (libc `prctl`/BPF by hand, or `seccompiler`) is the next hardening step.
3. **User namespaces are required for the network isolation**; they work for this service user on the VM. Elsewhere the
   helper runs without a private netns and says so in the log (`require_netns` turns that into a refusal).
4. Providers are **on demand only** (a widget request triggers a call). No scheduler, so a publisher only updates
   while something asks for its `summary`-type channel. A periodic trigger belongs with the server-side scheduler (2c).
5. The cross-add-on `allow` list names add-on ids chosen by the *publisher*; a reader needs no consent. Anything
   published is visible to every listed add-on and, through them, to their widgets. Do not publish personal data to
   third-party ids.
6. Defaults (fuel 20 M, 16 MiB, 5 s/30 s, breaker 3/5 min/2 min, 4 helpers) are guesses to tune on real providers.
7. Helper build needs crates.io access once (not in the offline cache); `cargo vendor` would make it hermetic.
8. `stop_addon` is not yet called by the admin disable/revoke handlers (they rely on the 410 + 60 s idle exit).

### Deferred to 2c and later
* **2c (done on branch `addon-revamp/phase2c`, see the Phase 2c section below)** — original plan: process supervisor for ffmpeg/RTSP-class `service` components: reuse the helper's confinement code
  (`sandbox.rs`) as a launcher, per-component cgroup v2 slice (cpu/memory/pids, needs a delegated cgroup or a systemd
  unit — the first thing that needs root/sudo, so it needs your sign-off), restart policy with the same breaker, stdout
  framing/health checks, a per-component network allow-list (netns + explicit forwarder) for RTSP, hardware access via
  the existing `addon_capabilities` grants, and a scheduler for periodic provider calls.
* seccomp allow-list for the helper; `stop_addon` wiring; per-client scoping; everything still listed under 2a.

---

## Phase 2c (branch `addon-revamp/phase2c`): process supervisor for service-tier components

A *service* is a long-running native program shipped inside a signed package (ffmpeg/RTSP-class). It is **off by
default** (`SCREENTRA_CAST_ADDON_SERVICES=1` plus `SCREENTRA_CAST_ADDON_LAUNCH_BIN`), needs the existing
trust/grant checks **and** an explicit per-add-on "services" approval, and runs only inside the sandbox below. If any
required layer is unavailable the service is *not started* (fail closed) and the status says why.

### Also in this phase
* **Explicit "providers" approval** (asked for after 2b): `Grant.approvals.providers`, off by default, set only by an
  admin via `POST /api/addons/_v2/<id>/approvals/{providers|services}` (`DELETE` withdraws), written to the audit log (who/when/what, bound to the grant). The
  gateway refuses provider calls and `enable` without it (`approval_required`); a grant change/update resets it.
* **`services` approval**: same mechanism; doubles as the execution approval for any package that ships code
  (`is_high_risk`; `network_connect` is now high-risk too).
* **Scheduler** (`addon_runtime/scheduler.rs`): a provider `widget_provide` channel may declare `schedule_s`
  (30–86400, only for channels without required params). One background loop calls due providers (≤ 8 per tick, only
  enabled + approved + active add-ons) and runs the enforcement sweep; global kill switch / disable / revoke stop it.
* **`stop_addon` is now wired** into admin disable / remove / revoke / update and the sweep (providers **and** services).

### Components and manifest
Two new capabilities (both validated at pack/install time, `addon_pkg/service.rs`):
* `service_runtime`: `{component, restart: on_failure|always|never, memory_mb 16–4096, pids 4–1024, cpu_percent 5–800,
  tmp_mb 1–1024, nofile 16–4096, health_silence_s 0|5–3600}` (defaults 256 MB / 64 pids / 100 % / 64 MB tmp / 256 fds).
* `network_connect`: `{targets: [{name, component, host (IP or lowercase DNS name), port}]}`, ≤ 8 targets.

### Launcher (`screentra-addon-launch`, 450 KB, same crate as the WASM helper)
Chain: **A** (launcher) → **B** (pid-namespace parent) → **init (PID 1)** → **component (PID 2)**.
* A joins its cgroup, `unshare(NEWUSER)` (maps to its own uid, `setgroups deny`), then `NEWNET|NEWIPC|NEWUTS`, brings
  `lo` up; B does `NEWPID`; init does `NEWNS`, builds a tmpfs root (read-only binds of `/usr`, `/lib*`, `/bin`, `/sbin`,
  `/etc/alternatives`, `/etc/ld.so.cache`; the staged, digest-verified package at `/app` read-only; a size-limited
  `noexec` `/tmp`; a minimal `/dev` of null/zero/urandom/random; `/proc` of the pid namespace), `pivot_root(".", ".")` +
  detach (nothing of the old root remains), drops all capabilities and the bounding set, `no_new_privs`, rlimits,
  seccomp, then forks the component. The component sees only `/app /usr /lib* /bin /sbin /etc(min) /dev /proc /tmp`
  (no `/home`, no data dir, no `/etc/shadow`), PIDs 1 and 2, and an empty network namespace with only `lo`.
* Control channel: fd 3 (`SOCK_SEQPACKET`, JSON + `SCM_RIGHTS`) between server and launcher; everything else is closed.
* **No orphans**: `PDEATHSIG` chain, control-socket EOF, `cgroup.kill`, plus the supervisor kills the whole cgroup.

### Enforced vs. not (with evidence)
| Property | Status | Evidence (measured on the VM) |
|---|---|---|
| Private filesystem view, read-only code, `/tmp` limited + noexec | **enforced** | `launch.rs` private_world test: only app/usr/lib/bin/sbin/etc/dev/proc/tmp visible, writes `EROFS` except `/tmp`; disk-fill stops at `tmp_mb` |
| Capabilities / `no_new_privs` / own pid+net+ipc+uts+mount+user ns | **enforced** | `CapEff/CapBnd = 0`, `NoNewPrivs 1`, PIDs `[1,2]`, `setuid(0)` fails; verified by the server from the launcher's report |
| Namespace/privilege escapes | **blocked (deny list)** | ptrace, mount family, unshare, setns, pivot_root, chroot, bpf, io_uring, userfaultfd, keyctl, perf_event_open, reboot, kexec, init_module, open_by_handle_at, user/net `clone` flags → `EPERM`; `clone3` → `ENOSYS` |
| Memory limit | **cgroup `memory.max` (+`swap.max 0`, `oom.group`)** when a delegated cgroup exists; **else `RLIMIT_DATA`** (heap/anonymous only) — status says which | cgroup: 64 MiB bomb OOM-killed, peak 64 MiB; fallback: bomb stops at 56 MiB (limit 64) / 88 MiB (limit 96) |
| Process limit | **cgroup `pids.max` or `RLIMIT_NPROC`** | fork bomb capped at 14 extra processes (`pids=16`) in 52 ms; 15 with nproc 20 in the launcher test |
| CPU limit | **cgroup `cpu.max` only if the cpu controller is delegated; else `RLIMIT_CPU` hard-kill + `nice` only — reported "NOT enforced (nice only)"** | `cpu.max=10 %` → used 10.1 % of one CPU over 4 s (3.58 s throttled); `RLIMIT_CPU=1` → killed at 1.004 s |
| Network | **no network except an allow-listed relay** (below) | `ENETUNREACH` to the internet/LAN, `ECONNREFUSED` to the server's own loopback ports |
| Orphans after server death | **enforced** | supervisor dropped without stop: all processes gone in 3 ms; `kill -9` of the real test server: gone in 0.06 s |
| Restart policy / breaker | **enforced** | backoff 1 s→60 s (test 100/200/400 ms); breaker opened after 3 failures in 0.93 s, no starts while paused, retried after the cooldown (real: 3 failures/5 min → 2 min pause) |
| Health | **output-silence watchdog** (`health_silence_s`) + exit status | silent service restarted after 6.08 s (limit 5 s) |
| Stop on disable/revoke/update | **enforced** | revoke: service processes gone in 0.0 s on the test instance; update (new digest) stops the old service |
| seccomp | **deny list only** (not an allow list) | see gaps |
| Start latency | measured | reconcile → running (stage, cgroup, 6 namespaces, pivot_root, seccomp, first output): ~360 ms; ffmpeg 2 s `testsrc` encode inside the sandbox: exit 0 |

### Network allow-list for RTSP (what is and is not enforced)
The component has **no network of its own**. For each declared `network_connect` target the launcher listens on a
loopback port inside the component's netns (`127.0.0.1:20000+index`, passed as `SCREENTRA_NET_<NAME>`); every connection
is relayed through a descriptor the *server* opens, after the server re-checks:
the target is in the manifest for that component; the resolved address is not loopback/link-local/multicast/
unspecified/broadcast/reserved (the server's own services and cloud-metadata addresses are unreachable; the LAN is
allowed by design because cameras live there); ≤ 60 connects/min. **TCP only**: RTSP must use TCP-interleaved
transport (`rtsp_transport tcp`); UDP is not available. DNS names are resolved by the server at connect time. A target
pointing at the server itself is refused (`connects_refused` in the status).

### cgroup v2 without root
No root script was needed. As user `tech`, `systemd-run --user --scope -p Delegate=yes` yields a delegated cgroup
subtree; `CgroupManager` (`addon_runtime/cgroup.rs`) moves only its own process lineage into a leaf, enables
controllers, and creates one cgroup per service with memory/swap/oom-group/pids/cpu limits. It refuses (and reports the
fallback) if unrelated processes share the cgroup or memory+pids are not delegated.
* Test instance: `/home/tech/addon-phase2-test/start_scoped.sh` (starts it inside the scope `screentra-addon-phase2-test.scope`,
  2 GiB / 600 tasks) and `stop_scoped.sh` (undo). Neither touches the production unit.
* **Production would need `Delegate=yes` (optionally `DelegateSubgroup=`) in the `screentra-cast-server` unit**; that is
  a deliberate decision for the owner and was *not* applied. Without it services still run, with the rlimit fallback
  and the weaker CPU story above (status shows `cgroup=false`).

### Tests (2c)
* Helper (`addon-host`): 37 (14 unit + 1 fixtures + 11 launcher hostile + 11 process). Launcher tests: private world, escape
  syscalls, fork bomb, memory bomb, CPU spin, disk fill, orphans (component SIGKILL / launcher SIGKILL / server EOF),
  graceful vs forced stop (stubborn component killed after 501 ms with a 500 ms grace), network relay allow-list, real
  `ffmpeg` on a local `lavfi testsrc` (never a camera), bad env fails closed.
* Server: 13 supervisor tests (`service_tests.rs`: start/approval gate, restart/backoff/breaker, watchdog, fork/memory/CPU bombs
  via cgroup and via fallback, orphans, update/revoke/disable, address policy, cgroup limits and `cgroup.kill`), manifest and
  `schedule_s` validation tests, scheduler e2e, approval tests; admin `_services` route (`GET /api/addons/_v2/_services`).
* Whole-server run: 655 passed (baseline 636) under the delegated scope with the launcher; no `sudo`/`systemctl`/`killall`/
  `pkill` call recorded by the PATH shims (0 lines).

### Residual risks / gaps (please review)
1. **seccomp is a deny list, not an allow list.** An allow list for ffmpeg-class programs needs a long syscall list that
   varies by build/codec; I did not guess one. Everything not listed stays available, so a kernel bug in an allowed
   syscall or the user-namespace/mount surface remains reachable from a component. Next step: record real ffmpeg traces
   and build an allow list.
2. Services run as the **same uid** as the server (mapped into a user namespace with no capabilities). A kernel
   user-namespace exploit would run as that user. Ubuntu's `apparmor_restrict_unprivileged_userns` (or
   `kernel.unprivileged_userns_clone=0`) makes the launcher fail closed ("isolation unavailable").
3. CPU limiting needs the cpu controller delegated; otherwise only `nice` + `RLIMIT_CPU`. Fallback memory limit covers heap
   only (file-backed/shared/stack memory is not counted); `/tmp` is tmpfs and counts against memory.
4. RTSP only over TCP; no UDP; DNS resolved server-side; the LAN is reachable through declared targets.
5. Staging copies the package into the run dir (≤ 256 MiB per service, ≤ 4 services) while a component runs.
6. Defaults (256 MB / 64 pids / backoff 1 s→60 s / silence watchdog) are guesses to tune with a real camera pipeline.
7. The supervisor reconciles every ~10 s, so a newly approved service starts within about that interval.
8. Hardware access (GPU/V4L2) is not exposed to components; it needs explicit `addon_capabilities` plumbing.

## Phase 3 (branch `addon-revamp/phase3`): Weather becomes a bundled first-party add-on

Weather was cut over directly (no shadow mode). The core no longer contains NWS/Nominatim code or weather
renderers. `/api/weather/*` and `/weather.html` remain as **compatibility shims for two releases** (0.1.10,
0.1.11), and are removed in 0.1.12.

### What moved
| Was (core) | Now |
|---|---|
| `api.rs` NWS forecast + text helpers + Nominatim lookup (~445 lines, 6 tests) | `addon-packages/screentra-weather/provider` (Rust → WASM, provider `nws`) |
| `static/js/weather.js` (classic templates), player.js weather renderers/loaders, `weather.html` iframe | widget `forecast` frame: `classic.js`, `template-sdk.js` (the core template engine, as an SDK inside the add-on), Meteocons |
| in-process weather cache (300 s, stale ≤1 h) | gateway caches: `forecast` 300 s, `lookup` 600 s; egress `nws_points` 3600 s, `nominatim` 600 s, other NWS channels 300 s |

### Runtime additions (used by weather, generic)
* `limits.fuel` per provider component (1M–200M; helper hard cap 500M).
* **Public provider channels** (`"public": true` on `widget_provide`): served on `/api/addons/{id}/public` and
  `/api/addons/{id}/public/{channel}` without a session, **only** while the signer's live trust tier is
  `first_party`. Anything else (another tier, a non-public channel, `events_publish` channels) gets the same 404
  as an unknown channel. The descriptor lists public channels only, without hosts or approval state.
* Soft errors: a provider answer of exactly `{"$error": code}` is not cached. The gateway serves its stale copy if
  it has one, otherwise 502 `provider_unavailable`. A *stale* egress answer counts as an upstream failure for the
  weather provider (the core never reused raw upstream documents).
* `application/*+json` (NWS `geo+json`) is parsed as JSON.
* Defaults: widgets, providers and seeding are **on** unless the env flag is `0/false/no/off`. Services stay
  opt-in, and the `cfg(test)` binary keeps everything opt-in.
* Seeding a first-party package pre-approves `providers` and audits it as `addon.approval.grant` with
  `actor=seed`. Admins can still revoke it.

### Compatibility shims (remove in 0.1.12)
* `GET /api/weather/forecast` and `/api/weather/lookup` (`src/weather_compat.rs`): the old validation messages,
  4-decimal coordinates and `weather_meta` shape (stale responses get `stale: true` and the old `stale_reason`),
  and the old error statuses and messages. If the add-on is missing, disabled or unapproved: 503 "Weather add-on
  is not installed, enabled or approved".
* `/weather.html?lat=…&lon=…&template=…` mounts the add-on frame (`static/js/weather-shim.js` maps the old
  query parameters to props). Calendar `incweather` and the editor still use these routes.
* Data: zero-copy. Weather configuration lives in widget props (layouts, presets, `custom_icons` from
  `widget_preset_assets`) and is handed to the frame unchanged (only the core's private `_weather*` runtime keys
  are dropped). Nothing is copied, rewritten or deleted. The v1 `weather-widget-standard-us-ca` record (template
  registrations) is left in place. The v2 runtime has no per-add-on settings store yet. If one is added, a copy
  migration goes there.

### Player
`buildWidgetHTML` renders a weather widget as an add-on slot. A MutationObserver mounts it through
`ScreentraAddonWidgetHost.mountPublicWidget`, which uses the public descriptor and data routes, reads are
bounded, and the frame has no network access. Players need no session for first-party weather.

### Parity evidence
* Rust e2e (gateway → real helper → the add-on's wasm, mock DNS/transport) reproduces the **unchanged** pre-Phase-3
  golden `tests/golden/weather_forecast_nws.json`: fresh, cached, stale, 502 and validation, with the exact
  4 upstream URLs.
* The provider's native tests reproduce the core NWS text-helper golden.
* Frame vs old renderers: 11 template + 4 classic cases are byte-identical (`tests/weather-addon-frame.integration.js`).
* Live HTTP on the test instance, old core binary vs new (7 cities including a non-US 502, 5 lookups, 4 validation
  cases): 16/16 identical (`fetched_at` masked).

### Known differences
`fetched_at` has whole seconds. The upstream User-Agent is `ScreentraCast-AddonHost/1`. There is a rate limit of
120 req/min per add-on. NWS alerts whose parsed payload is over 256 KiB are dropped (the forecast still works).
The lookup transport failure message is now "Location lookup unavailable". A lookup can now serve a stale copy.
JSON with duplicate keys fails the provider's typed parse. The classic templates keep the old °F-as-°C bug on
purpose (parity). Weather variables inside *non-weather* templates now render empty.

### Still in core (follow-ups)
* The editor's weather previews and location search (`app.js`/`editor.js`), which use the shims.
* The calendar `include_weather` path.
* The Python player-client renderer.
* Core `weather-icons.js`/Meteocons copies, used by the editor.

### Release
See `addon-packages/screentra-weather/README.md`. The package must be signed with the first-party release key
on the release machine. Test instances use a separate test first-party key.

## Phase 4 (branch `addon-revamp/phase4`): Traffic becomes a bundled first-party add-on

Traffic follows the weather pattern: `addon-packages/screentra-traffic` (WASM provider + sandboxed widget frame +
public channels + an `events_latest` channel for the calendar), compatibility routes in the core for two releases,
and the core traffic code removed.

### What moved
| Was (core) | Now |
|---|---|
| `src/traffic.rs` (4,639 lines, 20 tests) + `src/traffic/characterization.rs` (3 golden tests) | `provider/src/core.rs` + `core/characterization.rs`: the same code, run in the provider behind a reqwest-shaped client (`provider/src/http.rs`). Edits are marked `Phase 4:`: the `PENNDOT_RCRS_LIVE_URL` override is gone, and `buffer_unordered(16→64)` makes one host batch per round |
| `api.rs` `traffic_events` / `traffic_map_image` (~385 lines) | `provider/src/lib.rs` (`events`, `map`) + `src/traffic_compat.rs` (old routes) |
| player.js `ripleyLoadTrafficData`, the `buildWidgetHTML` traffic card, `traffic-runtime.js` on the player/preview | widget `events` frame: `widget.js`, `card.js` (verbatim card), `template-sdk.js` (engine), `traffic-runtime.js` (verbatim, on a storage-backed root) |

The editor (`index.html` + `editor.js`) still loads `traffic-runtime.js` and uses the compatibility routes for its
previews. The template engine's traffic helpers stay in player.js because other widget types share the engine.

### Runtime additions (generic)
* **POST egress channels** with a fixed JSON `body` from the manifest (Saskatchewan / Atlantic 511 list queries).
  The provider cannot change the body.
* **`deliver: "raw"`** egress channels (provider-only): the provider gets `{content_type, base64}` and decodes it
  itself (gzip map icons, HTML tooltips, images). `content_types: ["*/*"]` is allowed for raw channels only, and
  `max_bytes` can go up to 4 MiB. A package may declare at most 96 raw egress channels; every other kind keeps its
  limit of 16.
* **Batched host fetches**: `{"batch": [...]}`, at most 64 items, run 16 at a time on the server, answered in order.
  A batch is one host op against the call's `fetches` budget; every item still goes through the channel's
  policy, cache and rate limit.
* Provider component limits `output_kb` (1–1024; the gateway caps provider output by it), plus string parameters
  up to 512 characters and `network_egress` capability parameters up to 32 KiB rendered (8 KiB for other kinds).
* **Per-display widget storage** for public first-party widgets: `storage.get` / `storage.set` in the host shell,
  stored in the display page's localStorage under `screentra-addon:<id>:<key>` (≤16 keys, ≤12 KiB values).
  `screentra.traffic`'s closure-tracking key is aliased to the player's old key
  `screentra-cast.traffic-closure-tracking.v1`, so aging state carries over without a copy.
* The helper reports `memory_bytes` with each result. The gateway logs fuel/memory at debug level and warns past
  75 % of the fuel budget.

### Compatibility shims (remove in 0.1.12)
* `GET /api/traffic/events` and `/api/traffic/map.png` (`src/traffic_compat.rs`) keep the old validation (messages,
  radius clamp 1–100, finite/range checks), response shapes and statuses. They call the public `events` / `map`
  channels in-process. If the add-on is missing, disabled or unapproved: 503 "Traffic add-on is not installed,
  enabled or approved". If the runtime is off: 503. Map key missing: the old 503 message.
* **Settings**: `LegacyEnvSecrets` makes the old environment variables answer for the add-on's empty secret slots
  (`PENNDOT_RCRS_USERNAME`+`PASSWORD` → `penndot_rcrs`, `TRAFFIC_511NY_API_KEY`, `GOOGLE_MAPS_STATIC_API_KEY`) with
  the core's own "configured" rules. A stored slot wins. Values are never logged.
* **Pages/data**: zero-copy. Traffic configuration stays in widget props and presets. The player only drops its
  private `_traffic_data*` keys and adds `_traffic_widget_id` (the closure-tracking namespace). The v1
  `traffic-standard-us-ca` record is left in place.
* Map images inside templates still load from `/api/traffic/map.png` (an `<img>` is the only way a sandboxed frame
  shows one under `img-src 'self' data:`). Removing that route needs a raw public image route first (follow-up).

### Player
`buildWidgetHTML` renders a traffic widget as an add-on slot after the weather slot. Presets are still hydrated by
`ripleyHydrateTrafficTemplates` before mounting. The frame loads data via `getData('events', …)`, renders after the
data arrives like the player did, refreshes template widgets every 15 minutes, and keeps closure state through the
storage bridge. The player's own traffic load/refresh is gone. `preview.js` `refreshPreviewTraffic` is a no-op.

### Parity evidence
* Provider crate: the 20 moved unit tests and 3 golden tests (`traffic_normalizers`, `traffic_helpers`,
  `traffic_provider_selection`, unchanged files under `tests/golden/`) pass against the moved code. Its e2e tests
  reproduce the unchanged `traffic_events_no_network` golden byte for byte.
* Server e2e (`addon_runtime::traffic_tests`: gateway → real helper → the add-on's wasm, mock DNS/transport):
  * the `traffic_events_no_network` golden again, with zero upstream calls;
  * PennDOT basic auth, cache, `events_latest` publish and the old 502;
  * Maryland CHART;
  * the Static Maps URL, byte-identical to the core's form encoding, image bytes and the old non-image message.
* Compat routes: the `traffic_map_image_validation` golden and the events validation half of
  `traffic_events_no_network`.
* Frame vs old player: 17 cases (11 card incl. unconfigured / provider error / manual blocking / long-term aging,
  6 template incl. repeat groups and the map placeholder) are byte-identical, with identical data requests and
  closure-tracking state (`tests/traffic-addon-frame.integration.js`, golden recorded from
  `addon-revamp/phase3` by `tests/support/traffic-addon-frame.record.js`).
* Live HTTP, old core binary (3900) vs new (3910) on the test instances, `fetched_at` masked: see the Phase 4
  report (`/home/tech/addon-phase4-test/compare-*.json`).

### Live-parity fixes found by the comparison
* A 100-mile 511PA request queued 64 tooltip fetches in one host op, over the helper's 8 KiB host-request cap
  (`bad_pointer`, 502). Host ops may now be 64 KiB.
* Nebraska coordinates differed by 1 ULP. Cause: the core parsed upstream JSON with serde_json's default float
  parser, which is fast but not always correctly rounded (`"-96.71214699999999"` parses to the double printed as
  `-96.712147`). The add-on parses the same upstream text, then its answer is serialized (shortest round-trip) and
  parsed again by the helper and the gateway. Parity needs: the provider uses the **default** parser (same doubles
  as the core), and the helper + server use `float_roundtrip` (re-parses are exact). Turning `float_roundtrip` on in
  the provider too moved a different coordinate the other way (`40.827077` vs `40.827076999999996`). Regression
  tests: provider `upstream_numbers_parse_like_the_core_did`, server `traffic_compat::float_tests`.
  Side effect: every other server-side JSON float parse is now correctly rounded (≤1 ULP change, more correct).

### Known differences
* `PENNDOT_RCRS_LIVE_URL` is gone, since a package reaches only its declared URLs.
* DriveNWT data files must match `https://drivenwt.ca/Dynamic/{file}`.
* Upstream fetches run 16 at a time per batch (the core ran 16 tooltips at a time).
* 511PA events come back in a deterministic order (the core used completion order).
* Provider output is capped at 1 MiB (the core had no cap; the player read up to 4 MiB). Map images are capped at
  4 MiB (core 8 MiB).
* `events` answers are cached for 30 s and may be served stale for up to 1 h when the upstream fails (the core
  answered 502).
* `fetched_at` has whole seconds. The upstream User-Agent is `ScreentraCast-AddonHost/1`.

### Still in core (follow-ups)
The editor's traffic previews and `traffic-runtime.js` copy, the Python player-client renderer (uses the shims), the
template engine's traffic helpers in player.js, and the `/api/traffic/map.png` image route.

### Release
See `addon-packages/screentra-traffic/README.md` (same flow as weather; both bundles go in `addon-seed/`).

## Phase 5 — RTSP camera as a first-party add-on (design)

### Inventory (what the core does today)
* Server: `GET /camera-stream.mjpeg` (`src/api.rs` `camera_stream_mjpeg`, ~200 LOC): admin session or player
  capability + layout-assignment check, global semaphore of 8, spawns `ffmpeg` (`SCREENTRA_FFMPEG_BIN`) with
  `-rtsp_transport tcp` (`camera_ffmpeg_args`, golden `camera_player_argv.json`) and streams multipart MJPEG.
  The stream URL (with credentials) is stored in plain text in the layout widget's `props.stream_url`;
  `redact_camera_stream_sources` / `preserve_camera_stream_sources` hide it from non-admin reads and keep it
  through redacted edits (golden `camera_redaction_preservation.json`).
* Kiosk: `player-client/scripts/screentra-player-renderer.py` has its own ffmpeg relay (`_serve_camera_stream`).
* Manifests: `camera-widget` (`rtsp-stream`, `host_renderer: camera`) and `magic-mirror-camera` (browser-local
  capture, `camera_capture` client capability, off by default). Widget code lives in `static/js/player.js`/`preview.js`.
* DB: no camera tables; `WidgetType::Camera` wire string `"camera"`.

### Target
* Package `screentra.camera` (first_party, signed), component `relay` with `tier: service`, run by the Phase 2c
  supervisor through `screentra-addon-launch`: own cgroup (memory.max, pids.max, cpu.max), seccomp, no fs writes
  except a tmpfs, **network allow-list per component** = exactly the camera `host:port` pairs declared in the
  install's grants (resolved once, connect() to anything else denied; no UDP, so RTSP is TCP-interleaved only;
  `rtsps` allowed on the same host/port).
* ffmpeg argv is built by the host from validated params only (fps 1–30, width 320–1920); the add-on cannot pass
  arbitrary ffmpeg options or URLs.
* Credentials: a per-camera **secret** (`camera.<id>.credential`) stored in the add-on secret store, injected by
  the host into the relay's environment/URL at spawn; layouts keep only `{camera_ref, host, port, path}`; the
  widget frame, editor and API never see it (redaction becomes a no-op for v2 widgets).
* Media to the widget: new constrained gateway route `GET /api/addons/v2/media/<addon>/<stream>` serving
  multipart MJPEG (and `?snapshot=1` single JPEG) from the relay's stdout; per-client grant check (player
  capability bound to a client that has the stream granted), per-stream fan-out (one ffmpeg per camera shared by
  viewers), global cap 8 kept. The frame gets an `<img>` URL through the bridge (`media.url(stream)`), no fetch().
* Grants: services approval **off by default** (`SCREENTRA_CAST_ADDON_SERVICES` unset ⇒ relay never starts);
  admin approves per install + per client (`camera.view` grant). Audit events: `addon.service.start/stop/crash`,
  `addon.camera.grant/revoke`, `addon.camera.stream.open/deny` (never containing URLs or credentials).
* Compat (two releases): `/camera-stream.mjpeg` and `WidgetType::Camera`+`rtsp-stream` stay as shims that map to
  the add-on stream (migrating `props.stream_url` into a secret on first read by an admin); Phase 6 deletes them.
* Tests: hostile (frame tries URL/credential exfil, unlisted host connect, UDP, argv injection via params,
  ungranted client, capacity exhaustion) and a local synthetic pipeline: ffmpeg `testsrc` → local RTSP server on
  127.0.0.1 (no real cameras).

### Status
Done (step 1):
* `src/addon_runtime/camera.rs`: `CameraDef` (scheme/host/port/path/fps/width/clients, `deny_unknown_fields`,
  strict validation), host-built ffmpeg argv (fixed `/usr/bin/ffmpeg`, `-rtsp_transport tcp`, `-an -sn -dn`,
  MJPEG to stdout, URL always `127.0.0.1:<relay port>`), `CameraRegistry` (cameras.json 0600; credential in
  `addon-secrets/screentra.camera/camera.<id>` 0600, write-only, symlinks refused; `can_view` = per-client
  `camera.view` grant), `MjpegSplitter` + `FrameHub` (one ffmpeg per camera, latest frame shared),
  `parse_legacy_url` for the `rtsp-stream` shim migration.
* Supervisor: `ensure_instance` runs host-built instances (`relay@<camera>`) of a package's `relay` component,
  only with the `services` approval, argv must be a `/usr/bin/` binary, the camera is the instance's only network
  target; binary stdout goes to the frame hub; `reconcile` never auto-starts `relay` and stops instances when the
  add-on is disabled/updated/unapproved.
* Synthetic camera `tests/fixtures/rtsp_testsrc_server.py` (ffmpeg testsrc → RTP/MJPEG → RTSP, TCP-interleaved
  only, UDP SETUP refused with 461, optional Basic auth, 127.0.0.1 only).
* Tests: `camera_tests.rs` (hostile definitions, argv, credentials, splitter, registry/grants, legacy URLs) and
  `service_tests::camera_relay` (end to end through the launcher sandbox; wrong credential; target allow-list;
  approval revoke stops the relay).
Done (step 2):
* Admin API `GET/PUT/DELETE /api/addons/_v2/_cameras[/{id}]` (admin only, unknown fields refused, credential
  write-only; audited `addon.camera.update` / `addon.camera.delete` with the granted/revoked clients).
* Media channel `GET /api/addons/screentra.camera/media/{id}` (multipart MJPEG, `?snapshot=1` one JPEG):
  admin session, player capability of a granted client, or a **media ticket**; `.../ticket` (player capability +
  `camera.view`) answers a URL with an HMAC ticket bound to camera + client, 5 min, per-process key.  Opens and
  denials audited (`addon.camera.stream`), 8 concurrent viewers, a relay nobody watches stops after 60 s.
* Package `addon-packages/screentra-camera` (signed + seeded like weather/traffic): `relay` service component
  (on-demand only; the host builds the ffmpeg argv) and the `view` widget frame (`<img>` of the ticket URL; never
  sees a URL, credential or capability).  SDK `mediaUrl(camera)`; host bridge `media.url` answers only for
  `screentra.camera` and only through the player's ticket function.  Player renders `camera` widgets with
  `props.addon_camera` in the add-on slot.
* Compat shim: `/camera-stream.mjpeg` keeps its auth rules; when the add-on is active and approved and services are
  on, the widget's legacy `stream_url` is migrated (idempotently) into camera `legacy-<hash(layout,widget)>` + its
  credential secret and served from the relay; otherwise the old in-process ffmpeg path runs (two releases).
* Live e2e on the 3920 test instance against the synthetic camera: 39/39 (hostile admin + media requests, ticket
  binding, sandbox/cgroup report, one network target, shim streaming, revoke stops relays, audit rows).
Not done: kiosk renderer relay (player-client python), editor UI for cameras, release bundling of the camera
seed outside the test instance, credential out of the ffmpeg argv.
Known limitation: the credential is part of the ffmpeg argv inside the sandbox (visible in the host's
`/proc/<pid>/cmdline`), exactly like the legacy core; moving it out needs RTSP auth in the relay broker.

### Phase 5 follow-ups found by browser checks
* `/api/addons/{id}/public` was 404 for a first-party add-on with no channels (the camera): the player never mounted
  the frame.  `public_descriptor()` now serves a channel-less widget add-on (Rust regression test).
* The camera frame never called `ScreentraWidget.start()`, so the SDK never sent `ready`/heartbeats and the host's
  watchdog kept reloading it; it also let `#cam{display:block}` override `hidden`.  Fixed + frame test asserts both.
  Verified in headless Chrome on 3920: ticket 200, `multipart/x-mixed-replace` stream, `<img>` 640px wide, picture shown.
* Traffic template engine now writes `font-family` for `text`/`variable_text` elements when `font_family` is set
  (phase4/5 only; test `tests/traffic-template-font.integration.js`).

## Phase 6 (branch `addon-revamp/phase6`): remove the compatibility layer (release 0.1.12)

Based on phase5 HEAD (`660dadd`). The phase4 font fix (`0de503f`, template engine `font_family`) was already identical
on phase5, so the merge (`a35fbf3`) had no conflict and no content change.

### Removed
* **Weather**: `src/weather_compat.rs`, `static/weather.html`, `static/js/weather-shim.js`, the
  `/api/weather/lookup` and `/api/weather/forecast` shims and their goldens.
* **Traffic**: `src/traffic_compat.rs`, the `/api/traffic/events` and `/api/traffic/map.png` shims, `POLICY_TRAFFIC`
  (re-applying it to the public add-on path would newly throttle player frames).
* **Camera (core)**: `/camera-stream.mjpeg`, the in-core ffmpeg relay (`camera_stream_mjpeg`, `camera_ffmpeg_args`,
  `camera_stream_options`, its limiter), the plaintext `stream_url` redaction/preservation helpers, the Phase 5
  camera shim, the bundled `camera-widget` (RTSP widget) manifest, and the RTSP preview code in `player.js` /
  `preview.js` / `editor.js` (`previewCameraAuthToken`, `startAuthenticatedCameraPreview`, `initCameraStreamWidgets`).
* **Kiosk renderer** (`player-client/scripts/screentra-player-renderer.py`): its own ffmpeg relay
  (`_serve_camera_stream`, `_camera_stream_command`, `CAMERA_*`, `initCachedCameraStreamWidgets`). A layout with a
  camera now always goes to the live server player (the add-on camera); the cached fallback shows "Camera available
  in the live player". `_camera_public_layout` stays so a layout cached from an older server never reaches Chromium
  with a URL.

### Kept (decided)
* `LegacyEnvSecrets` (traffic env-var fallbacks for empty secret slots). The earlier "remove in 0.1.12" list
  included it; it is kept by decision, so existing deployments keep working without re-entering keys.
* The v1 `weather-standard-us-ca` / `traffic-standard-us-ca` records and `READ_ONLY_ENDPOINTS` in `addons.rs`
  (metadata only; follow-up).
* The legacy paths stay in the middleware's open list so the 410 answer is reachable without a session.

### Legacy routes now
`/api/weather/lookup|forecast`, `/api/traffic/events|map.png` and `/camera-stream.mjpeg` answer **410**
`{"error":"gone","message":"<path> was removed in 0.1.12; use <replacement>","replacement":"<path>"}` (fixed text, no
runtime detail). The kiosk renderer's local proxy translates its own cached `/api/weather/forecast` and
`/api/traffic/events` requests to the add-on channels (4-decimal weather coordinates, radius clamp 1–100, payload
unwrapped, stale forecast marked as before), so already-installed players keep working without a reinstall.

### New
* `GET /api/addons/{id}/public/{channel}/image`: a public channel whose answer is
  `{"content_type","data_base64"}` is served as raw bytes (png/jpeg/gif/webp only, 4 MiB cap, `no-store`, `nosniff`;
  not configured → 503, anything else → 502). Template map images use
  `/api/addons/screentra.traffic/public/map/image` (category only for crash/closure/delay, as the provider draws).
* `static/addon-preview.html`: a generic host that mounts one add-on widget (used by the weather preview button).
* **One-time layout migration** at startup (`migrate_legacy_layouts`, after the add-on seed): every camera widget
  with a `stream_url` (or the RTSP `_addon_type`) becomes a `screentra.camera` camera: the URL goes to the camera's
  secret, `props.addon_camera` points to it, fps/width carry over, and `camera.view` is granted to the clients the
  layout is assigned to at that moment. An unparseable URL is refused: it is parked (mode 0600,
  `addon-secrets/screentra.camera/unmigrated/<id>`), removed from the layout, and the widget shows
  `props.addon_camera_error`. A storage error stops the server (fail closed: the public-read redaction is gone).
  Saving a layout with a camera `stream_url` is refused with 400 and a message pointing to the Camera add-on.
* Startup removes the retired bundled `camera-widget` install.

### Gaps
* Camera grants follow the assignment at migration time; later reassignments need an admin grant in the Camera
  add-on.
* Third-party callers of the removed routes get 410 and must move to the add-on channels.
* The signed installer (`player-client/install/player-client.sh`) embeds an older renderer copy and was not
  touched; newly installed players get the old renderer until the installer is regenerated and re-signed (the
  renderer's proxy translation covers its weather/traffic calls; its camera relay would get 410).

### Release (applied on `release/0.1.12-rc`)
1. `Cargo.toml` 0.1.10 → **0.1.12**; `screentra.weather`/`screentra.traffic`/`screentra.camera` → 0.1.12
   (weather/traffic `compat` 0.1.12–0.1.13, camera 0.1.10–0.1.13).
2. **First-party add-on release key** `ed25519:1f9011325d03ccdc` (`addon-packages/first-party-trust.json`,
   `first-party-addon-signing.pub`) is compiled into the server (`addon_pkg_host::builtin_trust_keys`, merged by
   `TrustStore::load_with_builtin`; a `trust.json` entry with the same id wins). It is first-party, scoped to
   `screentra`, and cannot sign revocations. Test keys only ever live in a test instance's `trust.json`.
3. The release workflow (`release-server-update.yml`, and `nightly.yml`) packs the three packages with
   `screentra-addon pack --key` from the `SCREENTRA_CAST_ADDON_SIGNING_KEY` secret, refuses a secret whose public
   key is not the built-in one, verifies each package (`screentra-addon verify --tier first_party` against the
   built-in trust file), and exports them with `SCREENTRA_CAST_ADDON_SEED_EXPORT_DIR` into the bundle's
   `addon-seed/`. The bundle manifest records `has_addon_seed` and `addon_seed_sha256` (signed); the updater checks
   the digest and installs `<install dir>/addon-seed`, which the server seeds from on start.
4. Still open: regenerate and re-sign the player installer for the kiosk renderer change; the fresh-install script
   does not lay out `addon-seed/`.
See `docs/release-notes/2026-12-03-0.1.12-legacy-removal.md`.
