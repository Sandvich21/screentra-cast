# Screentra Cast

Screentra Cast is a self-hosted digital-signage platform built for physical
displays. It combines a Rust management server with Linux player clients so
teams can design, schedule, publish, and monitor signage layouts across a fleet
of screens. Widget visibility can also follow a time trigger or data-table
condition; see [`docs/show-on-trigger.md`](docs/show-on-trigger.md). The platform supports reusable widgets, media, weather, news,
traffic, calendars, scheduling, remote client management, and signed client
updates.

**Physical displays only:** up to four displays per client device; virtual-display deployments are not supported.

## Current status

- **Latest stable release:** [`v0.1.20`](https://github.com/Sandvich21/screentra-cast/releases/tag/v0.1.20)
  (supersedes `v0.1.19`, whose GitHub release build failed and has no files). Notes: [`docs/release-notes/2026-12-07-0.1.20.md`](docs/release-notes/2026-12-07-0.1.20.md).
- **Latest release candidate:** [`v0.1.22-rc.31`](https://github.com/Sandvich21/screentra-cast/releases/tag/v0.1.22-rc.31)
  (pre-release; print labels from interactive layouts, printer test labels that follow the loaded media and local time, and larger bold label text defaults). Servers on the default `stable`
  update channel are not offered it; set the release channel to `rc` to opt in. Notes: [`docs/release-notes/2026-12-30-0.1.22-rc.31.md`](docs/release-notes/2026-12-30-0.1.22-rc.31.md).
- **Nightly:** [`nightly`](https://github.com/Sandvich21/screentra-cast/releases/tag/nightly),
  rebuilt from `main`; untested, not for production
- **Validated server platform:** Debian 13 amd64. Ubuntu Server amd64 with `apt`
  and `systemd` is expected to work; validate it before production use.
- **Appliance ISO:** not working yet (amd64/UEFI work in progress; not shipped in
  releases)

## 0.1.20

`v0.1.20` supersedes `v0.1.19` (published, but its build failed and it has no files). It adds the E-sign bridge add-on (pairs signage with a standalone Screentra E-sign server; see
[`docs/esign/bridge.md`](docs/esign/bridge.md)), removes the built-in E-Signatures add-on (its `esign_*` tables and data
files are kept, not dropped) and fixes a bridge double send (notes:
[`docs/release-notes/2026-12-07-0.1.20.md`](docs/release-notes/2026-12-07-0.1.20.md)). Read "Before you update a server"
in the notes first if you used the built-in add-on.

## 0.1.16

`v0.1.16` supersedes `v0.1.14` and `v0.1.15`. Those GitHub releases were published, but their builds failed and have no files; use 0.1.16. This patch is the 0.1.14 product plus the 0.1.15 compatibility and test fixes, a `serde_json` 1.0.157 bump in the add-on host and the weather and traffic providers, and `max_server_version` 0.1.17 (notes: [`docs/release-notes/2026-12-07-0.1.16.md`](docs/release-notes/2026-12-07-0.1.16.md)). Read "Before you update a server" in the notes first.

## 0.1.15

`v0.1.15` was superseded by `v0.1.16`; its GitHub release build failed and has no files. It would have superseded `v0.1.14` (also no files) with a first-party add-on compatibility fix (`max_server_version` 0.1.16, exclusive) and a more reliable add-on CPU-limit test (notes: [`docs/release-notes/2026-12-07-0.1.15.md`](docs/release-notes/2026-12-07-0.1.15.md)).

## 0.1.14

`v0.1.14` adds the e-signature forms add-on (installed disabled) and layout destinations, makes PostgreSQL the only
database, and ships the security and reliability hardening from the server audit (notes:
[`docs/release-notes/2026-12-07-0.1.14.md`](docs/release-notes/2026-12-07-0.1.14.md)). Read "Before you update a
server" in the notes first.

## 0.1.13

`v0.1.13` is the first stable release since `v0.1.8`. It ships the code tested as `v0.1.13-rc.4`: the 0.1.12 add-on
revamp, offline-first players, font sync, the layout editor, data tables and offline forms, kiosk/touch/logging
fixes, and in-app server updates that restart themselves (notes:
[`docs/release-notes/2026-12-06-0.1.13.md`](docs/release-notes/2026-12-06-0.1.13.md)).
The 0.1.12 description below still applies.

## 0.1.12 (release candidate, superseded by 0.1.13-rc.1)

Weather, traffic and the RTSP camera now run as **first-party add-ons** on a
slimmer core instead of inside the server. They ship inside the signed server
update bundle (`addon-seed/`), signed with the first-party add-on release key
that the server trusts out of the box, and are installed automatically on start.

Breaking changes (full list and migration notes:
[`docs/release-notes/2026-12-03-0.1.12-legacy-removal.md`](docs/release-notes/2026-12-03-0.1.12-legacy-removal.md)):

- `/api/weather/*`, `/api/traffic/events`, `/api/traffic/map.png` and
  `/camera-stream.mjpeg` answer **410 Gone** with the add-on route that
  replaces them (`/api/addons/screentra.weather/public/…`,
  `/api/addons/screentra.traffic/public/…`, the Camera add-on's media route).
- `/weather.html` is gone; widget previews use `/addon-preview.html`.
- Camera widgets no longer store a stream URL. On first start, existing RTSP
  camera widgets are converted to Camera add-on cameras (the URL becomes a
  secret, viewing is granted to the displays the layout is assigned to); a URL
  that cannot be read is refused with a message in the editor.
- The traffic environment-variable keys (`PENNDOT_RCRS_*`,
  `TRAFFIC_511NY_API_KEY`, `GOOGLE_MAPS_STATIC_API_KEY`) still work.

Design and phase history: [`docs/ADDON_REVAMP.md`](docs/ADDON_REVAMP.md).

## Repository layout

- `src/` — Rust server
- `addon-packages/` — first-party add-ons (weather, traffic, camera) and the
  first-party add-on trust key
- `addon-host/` — sandboxed add-on helper and launcher
- `static/` — dashboard, previews, player pages, installers, and shared assets
- `player-client/` — canonical Linux player-client scripts and installer source
- `iso/` — appliance ISO build materials; see [`iso/README.md`](iso/README.md)
- `tools/` — bundle and migration utilities
- `tests/` — integration and contract tests

## Install a new server

Use a fresh Debian 13 amd64 server, or an Ubuntu Server amd64 system with
`apt`, `systemd`, network access, `curl`, and `sudo`. The installer creates the
PostgreSQL database, dedicated `board` service account, server-local TLS
certificates, and `screentra-cast-server.service`.

The release installer downloads the signed server update bundle, verifies its
manifest signature against the pinned server-update key (provisioned at
`/etc/screentra-cast/server-update-signing.pub`), checks the SHA-256 of the
binary, static files, add-on helpers and first-party add-on packages, and
installs them. Older releases that publish `SHA256SUMS` assets still work. If
an install fails part-way, fix the cause and rerun the same command.

```bash
# Stable, validated release. Use a release candidate or RELEASE=nightly only for testing.
RELEASE=v0.1.8
BASE="https://github.com/Sandvich21/screentra-cast/releases/download/$RELEASE"

curl -fsSLo /tmp/screentra-cast-server-install.sh \
  "$BASE/screentra-cast-server-install.sh"
chmod 0755 /tmp/screentra-cast-server-install.sh

sudo env \
  SCREENTRA_CAST_RELEASE_BASE_URL="$BASE" \
  SCREENTRA_CAST_TARGET_HOST=<server-ip-or-dns> \
  SCREENTRA_CAST_LOCAL_HOSTNAME=<server-ip-or-dns> \
  bash /tmp/screentra-cast-server-install.sh
```

After installation, open the displayed HTTPS dashboard URL and create the
first administrator. The installer does **not** create a default administrator
password. Keep the generated CA private to the server; distribute only the
published CA certificate to clients that need to trust it.

The installer creates a clean server and does not copy databases, layouts,
client assignments, runtime uploads, backups, certificates, or private keys
from another server. Migrate those items separately when replacing an
existing server. Uploaded media belongs in the server's runtime `uploads/`
directory (normally `/home/board/server/uploads`), not only in
`static/uploads/`.

## Install a physical display client

The supported client-install path is the signed bundle bootstrap served by a
running Screentra Cast server. It downloads the player bundle, verifies the
installer signature with the pinned client-update public key, and then runs the
canonical installer. Use a physical-display Debian device with `sudo`, Python 3,
`curl`, OpenSSL, and a supported Wayland/DRM stack.

Obtain the server's published CA certificate through a trusted transfer first.
Do not use `curl -k` or disable TLS verification. Then run the following on the
new client as the target installation user (normally `board`):

```bash
SERVER_URL=https://server.example:3000
CA_CERT=/path/to/screentra-cast-signage-ca.crt

# Use --cacert when the server uses its Screentra local CA. Omit it when the
# server certificate is already trusted by the client OS.
curl --fail --show-error --location --proto '=https' --tlsv1.2 \
  --cacert "$CA_CERT" \
  -o /tmp/screentra-cast-player-client-bundle-install.sh \
  "$SERVER_URL/install/player-client-bundle-install.sh"
chmod 0755 /tmp/screentra-cast-player-client-bundle-install.sh

sudo env \
  RIPLEY_SERVER_URL="$SERVER_URL" \
  RIPLEY_CA_CERT="$CA_CERT" \
  RIPLEY_MAX_DISPLAYS=1 \
  bash /tmp/screentra-cast-player-client-bundle-install.sh
```

For a GitHub release that publishes `screentra-cast-player-client-bundle.tar.gz`,
download and verify the bundle before extracting it:

```bash
RELEASE=v0.1.8
BASE="https://github.com/Sandvich21/screentra-cast/releases/download/$RELEASE"
WORK_DIR=/tmp/screentra-cast-player-client
mkdir -p "$WORK_DIR"

curl --fail --show-error --location --proto '=https' --tlsv1.2 \
  -o "$WORK_DIR/screentra-cast-player-client-bundle.tar.gz" \
  "$BASE/screentra-cast-player-client-bundle.tar.gz"
curl --fail --show-error --location --proto '=https' --tlsv1.2 \
  -o "$WORK_DIR/screentra-cast-player-client-bundle.tar.gz.sha256" \
  "$BASE/screentra-cast-player-client-bundle.tar.gz.sha256"
(cd "$WORK_DIR" && sha256sum -c screentra-cast-player-client-bundle.tar.gz.sha256)
tar -xzf "$WORK_DIR/screentra-cast-player-client-bundle.tar.gz" -C "$WORK_DIR"

BUNDLE="$WORK_DIR/ripley-player-client-bundle/payload/install"
openssl pkeyutl -verify -rawin -pubin \
  -inkey "$BUNDLE/screentra-cast-client-update.pub" \
  -sigfile "$BUNDLE/player-client.sh.sig" \
  -in "$BUNDLE/player-client.sh"

sudo env \
  RIPLEY_SERVER_URL="$SERVER_URL" \
  RIPLEY_CA_CERT="$CA_CERT" \
  RIPLEY_MAX_DISPLAYS=1 \
  bash "$BUNDLE/player-client.sh"
```

`SERVER_URL` and `CA_CERT` in this release example use the values defined in
the server-served example above. Release bundles may be prerelease-only; the
server-served bootstrap is the recommended path for the current stable server.

After installation:

1. Adopt the pending client in **Connected Clients**.
2. Confirm that the six-digit pairing code on the physical display matches the
   code shown by the server before clicking **Adopt Client**.
3. Assign a layout to the physical display.
4. Verify the client's heartbeat and physical output before production use.

Client identity, cached layouts, credentials, and runtime uploads are created
on the client or server during installation and are not stored in this source
repository.

## Build and test from source

The following packages are sufficient for a Debian 13 amd64 build host:

```bash
sudo apt-get update
sudo apt-get install -y \
  git build-essential cmake pkg-config libssl-dev libpq-dev postgresql \
  nodejs npm python3
```

Use a current stable Rust toolchain. Debian's packaged Rust version may be too
old for the versions locked in `Cargo.lock`:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
  | sh -s -- -y --profile minimal --default-toolchain stable
. "$HOME/.cargo/env"
```

Clone the repository and run the build/test checks:

```bash
git clone https://github.com/Sandvich21/screentra-cast.git
cd screentra-cast

cargo build --release
tools/test-postgres.sh cargo test --release
python3 -B -m py_compile tools/*.py player-client/scripts/*.py iso/tests/*.py

while IFS= read -r file; do node --check "$file"; done < <(git ls-files '*.js')
while IFS= read -r file; do bash -n "$file"; done < <(git ls-files '*.sh')
```

### Database and tests

PostgreSQL is the only supported database. The server reads
`SIGNAGE_DATABASE_URL` (libpq `key=value` form such as
`host=/var/run/postgresql dbname=screentra_cast user=board`, or a
`postgres://` URL) and applies the migrations in `migrations/postgres/` at
start-up. `SIGNAGE_REPOSITORY_BACKEND` may be left unset or set to `postgres`;
the old `sqlite` value is refused at start-up.

Durable server state is split on purpose. Postgres holds layouts, clients,
sessions, add-on key/value rows, and each client's latest add-on status report
(`client_addon_status`). Signed add-on packages (`addons-v2/`, `addons/`),
secrets and keys (`addon-secrets/`, `signing.key`, `google-directory.key`, `emergency-webhook.key`,
`esign/google-service-account.json`), `esign/pdfs`, `certs`, and media stay on
disk and are included in the existing full backup archive. In-memory nudge
observations and screenshots are not restored onto a promoted standby; clients
refill them on the next heartbeat or screenshot upload. See
`docs/runbooks/durable-state.md`. Consistent backups, the archive manifest,
and cold-standby restore (`--backup-create` / `--backup-restore`) are in
`docs/runbooks/cold-standby.md`.

For a PostgreSQL server on another machine, turn on TLS with the libpq
settings `sslmode`, `sslrootcert`, and optionally `sslcert`/`sslkey` in the
connection string, or `SIGNAGE_DATABASE_SSLMODE`, `SIGNAGE_DATABASE_SSLROOTCERT`,
`SIGNAGE_DATABASE_SSLCERT`, `SIGNAGE_DATABASE_SSLKEY` in `server.env`. Without
them nothing changes (the installer's local Unix socket never uses TLS).
Backups pass the same settings to `pg_dump`/`psql`. See
`docs/runbooks/postgres-tls.md`.

The Rust tests need a PostgreSQL server they can create databases on.
`tools/test-postgres.sh` starts a throwaway cluster (`initdb` from the
`postgresql` package) on port 55432, sets `TEST_DATABASE_URL`, runs the given
command (default `cargo test --bin screentra-cast`), and deletes the cluster
afterwards. Each test clones its own empty database from a migrated template,
so tests run in parallel. In CI, point `TEST_DATABASE_URL` at a Postgres
service (a role with `CREATEDB`) and the script runs the command directly. The
backup tests also call `pg_dump` and `psql` from `/usr/bin`.
`TEST_PG_TLS=1 tools/test-postgres.sh cargo test --bin screentra-cast db_tls`
also turns on TLS in the throwaway cluster (test CA, server and client
certificates) for the PostgreSQL TLS tests; CI runs them with
`TEST_PG_TLS_REQUIRED=1` so they cannot be skipped.

### Agent environment

Cloud agents use the checked-in [`.cursor/environment.json`](.cursor/environment.json)
so a machine can build and test the same way as GitHub CI
(`.github/workflows/ci.yml`). `rust-toolchain.toml` selects the stable Rust
toolchain with clippy. `.cursor/install.sh` installs PostgreSQL, Node 22,
pytest, Chrome, OpenSSL, and ffmpeg, then runs `cargo fetch --locked` and
`cargo build --tests --locked`. `.cursor/start.sh` starts PostgreSQL and
checks that `initdb` and OpenSSL are present for `tools/test-postgres.sh`.
Leave `TEST_DATABASE_URL` unset so that script starts its throwaway cluster,
as CI does. No secrets belong in these files.

When `AGENTS.md` is present at the repository root, follow it for agent
workflow. This section only covers machine setup.

Servers installed before PostgreSQL became the default kept their data in
`data/signage.db`. Current releases cannot open that file: import a copy of it
with `tools/migrate_sqlite_to_postgres.py` (see `--help`; `--dry-run` inspects
the file without writing anything), then set `SIGNAGE_REPOSITORY_BACKEND=postgres`
and `SIGNAGE_DATABASE_URL`.

### Server settings added in the hardening release

| Variable | Default | Purpose |
| --- | --- | --- |
| `SIGNAGE_DATABASE_POOL_SIZE` | `16` (1–256) | PostgreSQL connections in the pool. Dropped connections are replaced automatically. |
| `SIGNAGE_TRUSTED_PROXIES` | none | Comma-separated CIDRs of reverse proxies whose `X-Forwarded-For` is believed. Without it, rate limits use the socket peer address. The old `SIGNAGE_TRUSTED_PROXY=1` trusts loopback only. |
| `SIGNAGE_METRICS_ALLOW` | none | Comma-separated CIDRs that may scrape `/metrics` without signing in. Loopback is always allowed; anyone else needs an admin session. |
| `SIGNAGE_SIGNING_KEY_FILE` | `$SIGNAGE_DATA_DIR/signing.key` | Token-signing key (32 random bytes, mode 0600), created on first start. Rotate with `screentra-cast --rotate-signing-key`. See `docs/runbooks/token-signing-key.md`. |
| `SIGNAGE_LEGACY_TOKEN_GRACE_HOURS` | `168` | How long tokens signed with the old password-derived key (or the previous key after a rotation) keep working. |
| `SIGNAGE_ALLOW_UPDATE_DOWNGRADE` | off | Set to `1` to install a signed update bundle older than the running release. |
| `SIGNAGE_SHARE_HELPER_SOCKET` | `/run/screentra-cast-share-helper.sock` | Root helper socket used to mount backup shares (the server unit runs with `NoNewPrivileges`, so `sudo` cannot work). |

Existing servers that mount SMB/NFS backup shares need the helper socket once (the installer does this for new
installs): install `screentra-cast-share-helper.socket` and `screentra-cast-share-helper@.service` as written by
`static/install/screentra-cast-server-install.sh`, run `systemctl enable --now screentra-cast-share-helper.socket`,
and remove `/etc/sudoers.d/screentra-cast-share-helper`.

The server drains in-flight requests for up to 10 seconds on `SIGTERM` and before an in-app restart.

The release server binary is produced at:

```text
target/release/screentra-cast
```

The player-client bundle builder requires the client-update signing key to be
provisioned outside this repository:

```bash
SCREENTRA_CAST_PLAYER_SOURCE=player-client \
  python3 tools/build-player-client-bundle.py
```

Do not commit signing keys, server-local CA material, databases, credentials,
client identity, or runtime uploads.

## Build the appliance ISO

The appliance ISO does not work as of now. It is currently amd64/UEFI only and
is not a supported release or installation path. Its prerequisites and
validation requirements are documented in
[`iso/README.md`](iso/README.md). Do not describe an ISO as production-ready
until it has passed independent physical boot, installation, SSH, enrollment,
and native Wayland/DRM checks.

## GitHub source and release scope

The source repository intentionally excludes machine-local and runtime state,
including:

- `target/` and other build output
- databases, caches, logs, backups, and Hermes state
- runtime uploads and downloaded release output
- local certificates, private keys, and signing material

Large binaries, static release archives, installers, and future validated ISO
artifacts belong in GitHub Releases rather than the source tree. Release assets
are versioned software artifacts, not a backup of a running server's content.

## Server release updater

The System page can check the latest stable release from GitHub and apply the
signed `screentra-cast-server-update.tar.gz` asset. The updater preserves
runtime state, validates the detached manifest signature, swaps the binary and
static tree atomically, preserves the deployment-local CA, and restarts the
configured service. A failed static/CA step rolls back automatically.

Provision the release verification public key on each server at:

```text
/etc/screentra-cast/server-update-signing.pub
```

The private signing key must remain outside the repository and outside the
running server. The release workflow expects it in the GitHub Actions secret
`SCREENTRA_CAST_SERVER_UPDATE_SIGNING_KEY`. The checkbox on the System page is
off by default; enabling it opts the server into periodic stable-release checks
and automatic installation/restart.

The repository also publishes a mutable [`Nightly` prerelease](https://github.com/Sandvich21/screentra-cast/releases/tag/nightly)
from `main`. It contains the signed server update bundle and prebuilt player
client bundle from the current commit. The nightly release is rebuilt on pushes
to `main` and on a daily schedule, so its assets may be replaced. It is for
testing only; the server updater intentionally ignores prereleases and continues
to use the stable release channel.

Optional deployment overrides are:

```text
SCREENTRA_CAST_GITHUB_REPO=owner/repository
SCREENTRA_CAST_UPDATE_ASSET=screentra-cast-server-update.tar.gz
```

## Add-on manager

The System page now contains the first add-on manager slice. Administrators can
install, enable, disable, and remove versioned **declarative** add-on manifests
persisted below the runtime data directory. Manifests may include widget-type
metadata, an editor schema, a trusted existing `host_renderer`, and default
properties. The add-on owns the widget ID, label, schema, defaults, and data
contract; the server only supplies the generic host adapter named by
`host_renderer`. Signed client-extension packages are stored separately
for the gated client-delivery phase; no custom client code is loaded yet.

Core-owned namespaced addon storage is available through the authenticated admin
boundary at `GET|PUT|DELETE /api/addons/{addon_id}/storage/{storage_key}`. Values
are JSON text bounded to 64 KiB, keys are bounded to 128 bytes, and storage
uses a namespace/key contract with upsert and delete semantics. This API does
not expose raw SQL, arbitrary table creation, the core database, credentials,
or unrelated core tables; trusted server containers
remain disabled until their separate capability and isolation runtime exists.

Unsigned executable server code and client JavaScript are rejected. A signed
package is verified and stored, but it is not proof that a player has installed
or activated it. Client-facing inventory is available at
`GET /api/clients/{id}/addons`. It requires the enrolled per-client token (or an
administrator session) and only returns enabled client-extension manifests; it
does not expose package files or execute code. Authenticated package retrieval is
available at `GET /api/clients/{id}/addons/{addon_id}/package`; it returns only
the validated signed package members. The player heartbeat consumes that
inventory using the enrolled client credential, downloads only when the cached
version/digest is stale, verifies the package again against the pinned client
addon public key at `/etc/screentra-cast/addon-signing.pub`, and stages it under
the client data directory. Verification state is written to
`cache/addon-status.json` and reported to the authenticated
`POST /api/clients/{id}/addons/status` endpoint. The authenticated client
inventory response includes the current enabled addon manifests and the latest
bounded status snapshot, when one has been reported. The System → Add-ons panel
can inspect that status for enrolled clients without exposing client credentials
or package contents. The player removes previously staged, inactive addon
directories only after receiving a valid inventory that no longer lists them;
malformed inventories do not trigger cleanup. This is staged-package removal,
not runtime rollback, because client modules remain inert and are never loaded;
the renderer/runtime sandbox remains a separate gate.

Signed client-extension packages can now be uploaded as a `.tar.gz` containing:

```text
manifest.json
manifest.sig
client/<entrypoint>.js
```

The server verifies the detached Ed25519 signature against
`/etc/screentra-cast/addon-signing.pub` (or the
`SCREENTRA_CAST_ADDON_SIGNING_PUBKEY` override), validates the declared entrypoint
SHA-256, and stores the package without executing it. Earlier design-only documents for client runtime boundaries and trusted
server-container add-ons are archived in `docs/archive/`; they do not describe
shipped behavior. The `/api/addons/trusted-service/*` routes remain only as
admin-only compatibility shims (list routes return empty results; stage, approve
and disable return `410 Gone` with a "not available" message). The server does not
expose a gateway, pull images, or start containers. See `docs/ADDON_REVAMP.md`
for the add-on revamp plan and what was removed.

### First-party add-ons and release pins

Weather, traffic and the RTSP camera are first-party add-ons (`screentra.weather`,
`screentra.traffic`, `screentra.camera`). Camera widgets can use a local USB
camera or an RTSP stream; see [`docs/camera-widget.md`](docs/camera-widget.md). They are **bundled with the core release
and pinned to it**: each release's signed update bundle contains exactly one
version of each in `addon-seed/`, and the server seeds them on start (an
administrator's later disable or removal is kept). Packages are signed with the
first-party add-on release key in
[`addon-packages/first-party-trust.json`](addon-packages/first-party-trust.json),
which is compiled into the server; a key in the server's own
`/etc/screentra-cast/addon-trust.d/trust.json` with the same id takes precedence.
Third-party add-ons continue to use the signed-package path above.

## Player client installation and LAN adoption

The player client release bundle is intended for users who do not have Rust,
Python source dependencies, or a checkout of this repository. The GitHub Release
workflow publishes a signed bundle containing the generated installer, its
signature, the pinned client-update public key, and a manifest. The bundle does
not contain client identity, credentials, layouts, uploads, or runtime state.

When the installer is run without `SCREENTRA_SERVER_URL`, it sends a bounded LAN
broadcast discovery request. A Screentra Cast server replies only with its HTTPS
URL and published CA certificate. The installer validates the CA hash, asks the
user to confirm the discovered server (or select one when several are present),
and stores the CA before making HTTPS requests. Remote HTTP discovery is
rejected.

The first heartbeat registers the new client as a **pending adoption** candidate.
The display shows a six-digit pairing code on its no-layout screen, and the
matching code appears on the candidate card in **Connected Clients**. The user
confirms that the physical display and server card show the same code before an
administrator clicks **Adopt Client**. The code is only a physical-confirmation
value; it is not a client password or long-term credential.

After the code is confirmed, an administrator adopts the candidate from
**Connected Clients**. Repeating the installer on additional displays follows
the same flow; no server address needs to be typed. For unattended or
routed-network installs, the explicit override remains:

```bash
SCREENTRA_SERVER_URL=https://server.example:3000 \
  sudo bash payload/install/player-client.sh
```

First-party add-on packages are packed and signed by the release workflow with
the GitHub Actions secret `SCREENTRA_CAST_ADDON_SIGNING_KEY`; the build fails
unless every package verifies against the built-in first-party key.

The release workflow signs client installers with the separate GitHub Actions
secret `SCREENTRA_CAST_CLIENT_UPDATE_SIGNING_KEY`; it must match the pinned
client public key already provisioned on existing clients.

For an existing server replacement, preserve the original credentials, client
identities, TLS trust, database content, layouts, schedules, and runtime
media through a separate backed-up migration procedure.

## Project status

`main` carries `v0.1.14`. The latest stable server release is `v0.1.14`. Debian 13 amd64 is the validated platform;
Ubuntu Server amd64 and the appliance ISO need independent validation before production rollout. Security reports:
see [`SECURITY.md`](SECURITY.md).
