# Screentra Cast

Self-hosted digital signage. A Rust management server serves the web dashboard over HTTPS and stores application data in PostgreSQL. Linux kiosk players download assigned layouts and keep showing cached content when the server is unreachable. Signed add-on packages extend the server with live data and integrations.

One player drives one to four physical displays. Assignments are per display. Synchronized video walls and virtual displays are not supported.

- **Server** — layouts, media, schedules, client adoption, backups, and signed updates (`screentra-cast-server.service`).
- **Player** — a Linux kiosk that renders the assigned layout on the attached screens (`screentra-cast-kiosk@.service`).
- **Add-ons** — first-party weather, traffic, camera, and e-sign bridge packages shipped in the server release bundle.

[Releases](https://github.com/Sandvich21/screentra-cast/releases) · [Changelog](CHANGELOG.md) · [Security](SECURITY.md)

Debian 13 on amd64 is the validated platform for both roles. Ubuntu Server on amd64 with `apt` and `systemd` should be checked in your own environment before production use. The appliance ISO is not an installation path yet; see [`iso/README.md`](iso/README.md).

Pick a GitHub release that published installation files before you install or upgrade. The current stable release with those files is [`v0.1.20`](https://github.com/Sandvich21/screentra-cast/releases/tag/v0.1.20). `v0.1.19`, `v0.1.15`, and `v0.1.14` were published without files. Release candidates (latest: [`v0.1.22-rc.2`](https://github.com/Sandvich21/screentra-cast/releases/tag/v0.1.22-rc.2)) and the [`nightly`](https://github.com/Sandvich21/screentra-cast/releases/tag/nightly) tag are for testing. Nightly does not publish `screentra-cast-server-install.sh`. Read the matching notes under [`docs/release-notes/`](docs/release-notes/) before you upgrade.

## Server installation

### Prerequisites

A fresh machine with network access, `sudo`, and:

- Debian or Ubuntu with `apt-get` and `systemd`
- `curl`, `python3`, `sha256sum`, and `openssl`

The installer adds PostgreSQL, FFmpeg, and the SMB/NFS mount tools when they are missing. It must run as root.

### Quick install

Each release publishes `screentra-cast-server-install.sh` and a signed `screentra-cast-server-update.tar.gz`. The script is the fresh-install and reinstall entry point. It downloads that bundle from `SCREENTRA_CAST_RELEASE_BASE_URL`, checks the manifest signature against the pinned key it writes to `/etc/screentra-cast/server-update-signing.pub`, checks the SHA-256 of the binary, static files, add-on helpers, and first-party add-on packages, then installs them. Older releases that publish `SHA256SUMS` instead of the bundle still install.

Set `RELEASE` to the tag you chose. Set `HOST` to the DNS name or IPv4 address browsers and players will use. The certificate and the server's own URL use `SCREENTRA_CAST_TARGET_HOST`. The address printed at the end uses `SCREENTRA_CAST_LOCAL_HOSTNAME`. Set both to `HOST`. The default hostname, if you leave them unset, is `screentra-cast.home.arpa`, which only works after that name resolves to this machine.

```bash
RELEASE=v0.1.20
BASE="https://github.com/Sandvich21/screentra-cast/releases/download/${RELEASE}"
HOST=server.example

curl --fail --show-error --location --proto '=https' --tlsv1.2 \
  -o /tmp/screentra-cast-server-install.sh \
  "$BASE/screentra-cast-server-install.sh"
chmod 0755 /tmp/screentra-cast-server-install.sh

sudo env \
  SCREENTRA_CAST_RELEASE_BASE_URL="$BASE" \
  SCREENTRA_CAST_TARGET_HOST="$HOST" \
  SCREENTRA_CAST_LOCAL_HOSTNAME="$HOST" \
  bash /tmp/screentra-cast-server-install.sh
```

`SCREENTRA_CAST_RELEASE_BASE_URL` is required and must be an `https://` URL. If a fresh install stops part-way, fix the cause and run the same command again. Unfinished fresh-install steps stay pending and are safe to repeat.

The installer creates:

| Path | Purpose |
| --- | --- |
| `/home/board/server/screentra-cast-server` | Server binary |
| `/home/board/server/server.env` | Environment file (mode `0600`) |
| `/home/board/data/` | Uploads, backups, and logs |
| `/home/board/server/certs/` | Local TLS CA and server certificate |
| `screentra-cast-server.service` | systemd service, user `board`, listen `0.0.0.0:3000` |

PostgreSQL database `screentra_cast` is created for local peer authentication as `board`. Optional overrides, set in the same `sudo env`, are `BOARD_USER`, `BOARD_HOME`, `BOARD_INSTALL_DIR`, `BOARD_DATA_DIR`, `BOARD_LISTEN_ADDR`, and `SCREENTRA_CAST_POSTGRES_DB`.

### Verify the service

```bash
sudo systemctl status screentra-cast-server.service
sudo journalctl -u screentra-cast-server.service -n 50 --no-pager
```

The installer waits until `https://127.0.0.1:3000/api/setup/status` answers. A startup warning means the service did not respond within 90 seconds (`SCREENTRA_CAST_STARTUP_TIMEOUT`).

### First login

Open `https://HOST:3000` (port `3000` unless you changed `BOARD_LISTEN_ADDR`). The setup screen asks you to create the first administrator. The password must be at least 12 characters. There is no default administrator password.

`ADMIN_PASSWORD`, if you pass it to the installer, is kept only as a temporary bootstrap credential in `server.env`. The setup screen is how you create the real administrator account.

The local CA private key stays on the server at `/home/board/server/certs/screentra-cast-local-ca.key`. Players need the public certificate only. Copy it from the server rather than turning TLS verification off:

```bash
scp root@server.example:/home/board/server/static/install/screentra-cast-signage-ca.crt \
  "$HOME/screentra-cast-signage-ca.crt"
```

The same public certificate is also at `/home/board/server/certs/screentra-cast-local-ca.crt`.

### Updates

On an installed server, open **System**. The page checks GitHub for a signed `screentra-cast-server-update.tar.gz`, verifies it with `/etc/screentra-cast/server-update-signing.pub`, swaps the binary and static files, keeps application data, and restarts `screentra-cast-server.service`. The previous version is kept for rollback. The **stable** channel follows the latest stable GitHub release. Switch the channel to **rc** to take the newest published release, including release candidates. Automatic installation stays off until you enable it on that page.

You can also upgrade by rerunning the quick-install command with a newer `RELEASE`. That downloads the new bundle and restarts the service.

An in-app update from a server older than 0.1.13-rc.3 can need one manual restart: `sudo systemctl restart screentra-cast-server.service`. Details are in [`docs/runbooks/server-update-restart.md`](docs/runbooks/server-update-restart.md).

The installer refuses a server whose `server.env` is still on SQLite. Import that database with `tools/migrate_sqlite_to_postgres.py` first (`--dry-run` only reads the file), then rerun the installer.

## Client installation

### Prerequisites

A physical Debian machine attached to the displays, with:

- a Wayland/DRM stack the kiosk can use
- `sudo`, Python 3, `curl`, and OpenSSL
- the server's public CA certificate, copied by a trusted path (see [First login](#first-login))

On Debian and Ubuntu the installer uses `apt` to add the player packages it does not find, including Python, Chromium, Sway, seatd, FFmpeg, dbus, and CA certificates. It creates the `board` account when that account is missing, and installs under `/home/board/.local/share/screentra-client`. `SCREENTRA_BOARD_USER` selects a different account name. The account must not be root.

`RIPLEY_MAX_DISPLAYS` is the player display cap. Start with `1`. A player supports at most four outputs.

### Install from the server

This is the path to use once the management server is up. The bootstrap script is `/install/player-client-bundle-install.sh`. It downloads `player-client-bundle.tar.gz` from the server, verifies `player-client.sh` with the pinned client-update key, and runs that installer.

A new player does not have the pinned key yet. Install `screentra-cast-client-update.pub` from the same release you installed on the server before the bootstrap. The bootstrap also requires `RIPLEY_SERVER_URL` and the CA file (`RIPLEY_CA_CERT`). It does not read `SCREENTRA_SERVER_URL`. If `/etc/screentra-cast/client-update-signing.pub` is already present, the installer keeps it and rejects a bundle signed by a different key.

```bash
RELEASE=v0.1.20
BASE="https://github.com/Sandvich21/screentra-cast/releases/download/${RELEASE}"
SERVER_URL=https://server.example:3000
CA_CERT="$HOME/screentra-cast-signage-ca.crt"

curl --fail --show-error --location --proto '=https' --tlsv1.2 \
  -o /tmp/screentra-cast-client-update.pub \
  "$BASE/screentra-cast-client-update.pub"
sudo install -D -o root -g root -m 0644 \
  /tmp/screentra-cast-client-update.pub \
  /etc/screentra-cast/client-update-signing.pub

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

### Install from a release bundle

Use this when you want to verify the GitHub artifact on the player before anything runs. The archive root is `ripley-player-client-bundle`. `sha256sum -c` checks the tarball. `openssl pkeyutl -verify` checks `player-client.sh` against the public key inside the bundle. The installer then pins that key.

`SERVER_URL` and `CA_CERT` are the values from the server-served example above.

```bash
RELEASE=v0.1.20
BASE="https://github.com/Sandvich21/screentra-cast/releases/download/${RELEASE}"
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
  SCREENTRA_SERVER_URL="$SERVER_URL" \
  RIPLEY_CA_CERT="$CA_CERT" \
  RIPLEY_MAX_DISPLAYS=1 \
  bash "$BUNDLE/player-client.sh"
```

`player-client.sh` accepts `SCREENTRA_SERVER_URL` or `RIPLEY_SERVER_URL`. Remote installs require an `https://` URL. On a TTY on the same LAN, the shipped installer can discover a server (UDP port 3911) and ask you to confirm it before it continues. Over SSH, set the URL yourself. An SSH session that omits it stops and prints the same variable names.

`screentra-cast-player-client.sh` is retired and exits immediately. Use the bundle bootstrap or the release bundle above.

### Pair the player

1. The installer checks in with the server. In the dashboard, open **Connected Clients**. The player shows up as a pending client after its first heartbeat.
2. Read the six-digit pairing code on the physical display. It must match the code on that pending card. The code only confirms you are adopting the screen in front of you.
3. Choose **Adopt Client**.
4. Publish a layout and assign it to the display. Confirm the screen, then the heartbeat in **Connected Clients**.

If the kiosk is not on the panel after an SSH install:

```bash
sudo systemctl status screentra-cast-kiosk@0.service
sudo journalctl -u screentra-cast-kiosk@0.service -n 20 --no-pager
```

The installer also enables `screentra-client-heartbeat.service` and `screentra-client-updater.path`.

### Updates

**Connected Clients** offers **Update Client** when the player's reported version is older than the server. That queues `update_client`. The root-owned `screentra-client-updater.service` then downloads `/install/player-client.sh` and its signature from this server, checks the SHA-256 and the key at `/etc/screentra-cast/client-update-signing.pub`, and runs the installer. A player that is already newer than the server is left as it is.

Players that cannot take that update need a one-time reinstall with the commands above. Players from before 0.1.13 are covered in [`docs/runbooks/client-before-85718e4-manual-update.md`](docs/runbooks/client-before-85718e4-manual-update.md). Reinstalling a player gives it a new credential; remove the old entry on **Connected Clients** before it registers again.

## Add-ons, configuration, and further reading

First-party add-ons are installed from the signed server bundle and can be enabled or removed under **System → Add-ons**. The e-sign bridge talks to a separate Screentra E-sign server; setup is in [`docs/esign/bridge.md`](docs/esign/bridge.md). Package layout and the add-on model are in [`addon-packages/README.md`](addon-packages/README.md) and [`docs/ADDON_REVAMP.md`](docs/ADDON_REVAMP.md).

Server settings live in `/home/board/server/server.env`. Deeper operational notes:

- [Server update restart](docs/runbooks/server-update-restart.md)
- [PostgreSQL TLS](docs/runbooks/postgres-tls.md) for a database on another machine
- [Backup encryption](docs/runbooks/backup-encryption.md)
- [Token signing key](docs/runbooks/token-signing-key.md)
- [Release notes](docs/release-notes/) and the [changelog](CHANGELOG.md)

| Path | Contents |
| --- | --- |
| `src/` | Rust management server |
| `static/` | Dashboard, player pages, and installers |
| `player-client/` | Linux player scripts and installer source |
| `addon-host/`, `addon-packages/` | Add-on runtime and first-party packages |
| `migrations/postgres/` | Database migrations |
| `docs/` | Runbooks, release notes, and design notes |
| `iso/` | Appliance image build materials |

Report vulnerabilities through the [security policy](SECURITY.md).

## License

Screentra Cast is licensed under the GNU General Public License v3.0. See [LICENSE](LICENSE).
