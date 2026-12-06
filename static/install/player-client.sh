#!/usr/bin/env bash
set -euo pipefail

SERVER_URL="${SCREENTRA_SERVER_URL:-${RIPLEY_SERVER_URL:-}}"
DISCOVERED_CA_B64=""
DISCOVERED_SERVER_NAME=""
INSTALL_DIR="${SCREENTRA_CLIENT_DIR:-/home/${SCREENTRA_BOARD_USER:-board}/.local/share/screentra-client}"
# 0.1.13: helper links and user units belong to the player account, never /root/.local (the installer
# usually runs as root through sudo).
PLAYER_HOME="/home/${SCREENTRA_BOARD_USER:-board}"
if [ "$(id -u)" = "0" ]; then
    BIN_DIR="$PLAYER_HOME/.local/bin"
    SYSTEMD_USER_DIR="$PLAYER_HOME/.config/systemd/user"
else
    BIN_DIR="$HOME/.local/bin"
    SYSTEMD_USER_DIR="$HOME/.config/systemd/user"
fi
CLIENT_ID_FILE="$INSTALL_DIR/client-id"
HEARTBEAT="$INSTALL_DIR/screentra-client-heartbeat.py"
RENDERER="$INSTALL_DIR/screentra-client-renderer.py"
GPU_HEALTH="$INSTALL_DIR/screentra-gpu-health.py"
KIOSK_LAUNCHER="$INSTALL_DIR/screentra-kiosk.sh"
PREFLIGHT="$INSTALL_DIR/screentra-client-preflight.py"
DISPLAY_GOVERNANCE="$INSTALL_DIR/screentra-display-governance.py"
STATUS="$BIN_DIR/screentra-client-status"
ACTOR="$INSTALL_DIR/screentra-client-actor.py"
TRANSCRIPTION_ADMISSION="$INSTALL_DIR/screentra-stt-transcription-request-admission.py"
ROLLBACK_ADMISSION="$INSTALL_DIR/screentra-client-service-rollback-request-admission.py"
STATUS_ADMISSION="$INSTALL_DIR/screentra-client-service-status-request-admission.py"
STATUS_REPORT_ADMISSION="$INSTALL_DIR/screentra-client-status-report-admission.py"
ACTOR_SERVICE_FILE="$SYSTEMD_USER_DIR/screentra-client-actor.service"
ACTOR_SERVICE_NAME="screentra-client-actor.service"
SERVICE="$SYSTEMD_USER_DIR/screentra-client-heartbeat.service"
RENDER_SERVICE="$SYSTEMD_USER_DIR/screentra-client-renderer@.service"
KIOSK_SERVICE="$SYSTEMD_USER_DIR/screentra-kiosk-browser@.service"
SYSTEMD_KIOSK_UNIT="/etc/systemd/system/screentra-cast-kiosk@.service"
INSTALLER_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
MAX_SERVER_URL_BYTES=2048

read_bounded_file() {
    local path="$1" maximum="$2" value
    value="$(head -c "$((maximum + 1))" "$path" 2>/dev/null || true)"
    if [ "${#value}" -gt "$maximum" ]; then
        return 1
    fi
    printf '%s' "$value"
}

read_saved_server_url() {
    read_bounded_file "$1" "$MAX_SERVER_URL_BYTES"
}

discover_server() {
    local result
    if ! result="$(python3 - <<'PY_DISCOVERY'
#!/usr/bin/env python3
"""Discover Screentra Cast servers on the local IPv4 broadcast domain."""
from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import socket
import sys
import time
import urllib.parse

DISCOVERY_PROTOCOL = "screentra-cast-discovery-v1"
DISCOVERY_REQUEST = b"SCREENTRA_CAST_DISCOVER_V1"
MAX_RESPONSE_BYTES = 64 * 1024
MAX_DISCOVERY_RECORDS = 128
_DISCOVERY_FIELDS = frozenset({
    "protocol", "server_name", "url", "ca_pem_b64", "ca_sha256",
})


def sha256_bytes(value: bytes) -> str:
    return hashlib.sha256(value).hexdigest()


def validate_record(raw: object) -> dict[str, str] | None:
    if not isinstance(raw, dict) or set(raw) != _DISCOVERY_FIELDS or raw.get("protocol") != DISCOVERY_PROTOCOL:
        return None
    name = raw.get("server_name")
    url = raw.get("url")
    ca_b64 = raw.get("ca_pem_b64")
    ca_hash = raw.get("ca_sha256")
    try:
        if not isinstance(name, str) or not name.strip() or len(name.encode('utf-8')) > 128:
            return None
        if not isinstance(url, str) or len(url.encode('utf-8')) > 512:
            return None
    except UnicodeEncodeError:
        return None
    if any(ord(char) < 32 or ord(char) == 127 for char in name):
        return None
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme != "https" or not parsed.hostname or parsed.username or parsed.password:
        return None
    if parsed.path not in ("", "/") or parsed.query or parsed.fragment:
        return None
    try:
        port = parsed.port or 443
    except ValueError:
        return None
    if not 1 <= port <= 65535:
        return None
    if not isinstance(ca_b64, str) or len(ca_b64) > 128 * 1024:
        return None
    try:
        ca = base64.b64decode(ca_b64, validate=True)
    except Exception:
        return None
    if b"-----BEGIN CERTIFICATE-----" not in ca or len(ca) > 64 * 1024:
        return None
    if not isinstance(ca_hash, str) or ca_hash != sha256_bytes(ca):
        return None
    return {
        "server_name": name.strip(),
        "url": url.rstrip("/"),
        "ca_pem_b64": ca_b64,
        "ca_sha256": ca_hash,
    }


def _reject_duplicate_json_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("discovery JSON contains duplicate fields")
        result[key] = value
    return result


def _parse_discovery_json(text):
    try:
        return json.loads(
            text,
            object_pairs_hook=_reject_duplicate_json_keys,
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError("non-standard JSON constant")),
        )
    except (TypeError, ValueError, UnicodeError) as exc:
        raise ValueError("discovery response is not valid JSON") from exc


def discover(port: int, timeout: float) -> list[dict[str, str]]:
    request = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    request.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
    request.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    request.bind(("", 0))
    request.settimeout(0.25)
    try:
        request.sendto(DISCOVERY_REQUEST, ("255.255.255.255", port))
        deadline = time.monotonic() + timeout
        records: dict[tuple[str, str], dict[str, str]] = {}
        while time.monotonic() < deadline:
            try:
                data, _peer = request.recvfrom(MAX_RESPONSE_BYTES)
            except socket.timeout:
                continue
            try:
                raw = _parse_discovery_json(data.decode("utf-8"))
            except (UnicodeDecodeError, ValueError):
                continue
            record = validate_record(raw)
            if record:
                records[(record["url"], record["ca_sha256"])] = record
                if len(records) >= MAX_DISCOVERY_RECORDS:
                    break
        return sorted(records.values(), key=lambda value: (value["server_name"].lower(), value["url"]))
    finally:
        request.close()


def choose(records: list[dict[str, str]]) -> dict[str, str] | None:
    if not records:
        return None
    tty = None
    try:
        tty = open("/dev/tty", "r+", encoding="utf-8")
    except OSError:
        pass
    try:
        if len(records) == 1:
            record = records[0]
            print(
                f"Found Screentra Cast server '{record['server_name']}' at {record['url']}.",
                file=sys.stderr,
            )
            if os.environ.get("SCREENTRA_DISCOVERY_AUTO_ACCEPT") == "1":
                return record
            if tty is None:
                return None
            print("Use this server? [Y/n] ", end="", file=tty, flush=True)
            answer = tty.readline().strip().lower()
            return None if answer not in ("", "y", "yes") else record

        if tty is None:
            return None
        print("Discovered Screentra Cast servers:", file=tty)
        for index, record in enumerate(records, 1):
            print(f"  {index}) {record['server_name']} ({record['url']})", file=tty)
        print("Select a server number, or press Enter to cancel: ", end="", file=tty, flush=True)
        answer = tty.readline().strip()
        if not answer.isdigit() or not 1 <= int(answer) <= len(records):
            return None
        return records[int(answer) - 1]
    finally:
        if tty is not None:
            tty.close()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, default=3911)
    parser.add_argument("--timeout", type=float, default=2.5)
    args = parser.parse_args()
    if not 1 <= args.port <= 65535 or not 0.2 <= args.timeout <= 10:
        return 2
    selected = choose(discover(args.port, args.timeout))
    if selected is None:
        return 1
    print(selected["url"])
    print(selected["ca_pem_b64"])
    print(selected["server_name"])
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

PY_DISCOVERY
)"; then
        return 1
    fi
    local values=()
    mapfile -t values <<<"$result"
    if [ -z "${values[0]:-}" ] || [ -z "${values[1]:-}" ]; then
        return 1
    fi
    SERVER_URL="${values[0]}"
    DISCOVERED_CA_B64="${values[1]}"
    DISCOVERED_SERVER_NAME="${values[2]:-Screentra Cast}"
    return 0
}

is_ssh_session() {
    if [ -n "${SSH_CONNECTION:-}" ]; then return 0; fi
    if [ -n "${SSH_CLIENT:-}" ]; then return 0; fi
    if [ -n "${SSH_TTY:-}" ]; then return 0; fi
    local ppid=$$
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        ppid="$(ps -o ppid= -p "$ppid" 2>/dev/null | tr -d ' ' || true)"
        [ -z "$ppid" ] && break
        local cmd
        cmd="$(ps -o comm= -p "$ppid" 2>/dev/null | tr -d ' ' || true)"
        case "$cmd" in
            sshd*|ssh-agent*) return 0 ;;
        esac
    done
    return 1
}

INTERVAL="${RIPLEY_HEARTBEAT_INTERVAL:-30}"
ROLE="${RIPLEY_CLIENT_ROLE:-player}"
CLIENT_NAME="${RIPLEY_CLIENT_NAME:-$(hostname)}"
VERSION="${RIPLEY_CLIENT_VERSION:-0.1.13-rc.4}"
CLIENT_VERSION="$VERSION"
SOURCE_TARBALL_DIR="${RIPLEY_CLIENT_SOURCE_DIR:-/home/ripley/screentra-client-client}"
# Short git hash or "dev" if .git is missing. Used in no-layout.html footer.
BUILD="$(git -C "$SOURCE_TARBALL_DIR" rev-parse --short HEAD 2>/dev/null || echo dev)"

mkdir -p "$INSTALL_DIR" "$BIN_DIR" "$SYSTEMD_USER_DIR"
# Sanitize VERSION: must be a single shell-safe token. Anything with
# whitespace, parens, or shell metacharacters is replaced with the
# default. This prevents '13 (trixie)' or '0.1.0; rm -rf /' from
# corrupting the unit file's ExecStart line.
if printf '%s' "$VERSION" | grep -qE '[^A-Za-z0-9._-]'; then
    echo "WARN: VERSION value '$VERSION' contains unsafe characters; defaulting to 0.1.13-rc.4"
    VERSION="0.1.13-rc.4"
fi
printf "%s\n" "$VERSION" > "$INSTALL_DIR/VERSION"
if [ -z "$SERVER_URL" ] && [ -f "$INSTALL_DIR/server" ]; then
    SERVER_URL="$(read_saved_server_url "$INSTALL_DIR/server" 2>/dev/null || true)"
fi
if [ -z "$SERVER_URL" ]; then
    if discover_server; then
        echo "Using discovered Screentra Cast server: $DISCOVERED_SERVER_NAME ($SERVER_URL)"
    fi
fi
if [ -z "$SERVER_URL" ]; then
    if [ -t 0 ] && [ -t 1 ]; then
        # Interactive terminal (real TTY or 'ssh -t'): prompt the user.
        echo "Screentra player installer — server URL required."
        echo
        echo "Enter the Screentra Cast server URL (e.g. https://server.example:3000):"
        read -r SERVER_URL < /dev/tty || SERVER_URL=""
        while [ -z "$SERVER_URL" ]; do
            echo "Server URL cannot be empty. Enter the Screentra Cast server URL:"
            read -r SERVER_URL < /dev/tty || SERVER_URL=""
        done
        # Trim trailing slash, normalize scheme.
        SERVER_URL="${SERVER_URL%/}"
        case "$SERVER_URL" in
            http://*|https://*) ;;
            *) SERVER_URL="https://$SERVER_URL" ;;
        esac
        echo "Using server: $SERVER_URL"
    elif is_ssh_session; then
        # Non-interactive SSH session: explain how to pass the URL and how to
        # bootstrap the seat service so the kiosk can take over the display
        # once the user is at a real TTY (or after they start the seat service
        # from this SSH session).
        cat <<SSH_HINT >&2
ERROR: SCREENTRA_SERVER_URL is required for player install.

You are running this over SSH, so the installer cannot prompt for the URL.
Re-run with the URL set, for example:

  SCREENTRA_SERVER_URL=https://<server-host-or-ip>:3000 $0

Or pipe it through ssh:

  ssh user@host "SCREENTRA_SERVER_URL=https://<server-host-or-ip>:3000 $0"

Or use 'ssh -t' to allocate a TTY and let the installer prompt:

  ssh -t user@host $0

After install completes, start the system-level seat service so the kiosk
takes over a real TTY (you can do this from the same SSH session):

  sudo systemctl enable --now screentra-cast-kiosk@0.service

This will spawn  on the next free TTY and run the kiosk browser.
SSH_HINT
        exit 1
    else
        echo "ERROR: SCREENTRA_SERVER_URL is required for player install." >&2
        echo "Example: SCREENTRA_SERVER_URL=https://<server-host-or-ip>:3000 $0" >&2
        echo "Or run interactively from a terminal so the installer can prompt." >&2
        exit 1
    fi
fi

SERVER_URL="${SERVER_URL%/}"
if [[ "$SERVER_URL" != https://* && ! "$SERVER_URL" =~ ^http://(127\.0\.0\.1|localhost|::1)(:[0-9]+)?(/.*)?$ ]]; then
    echo "ERROR: remote player installs require an https:// server URL." >&2
    exit 1
fi

run_privileged() {
    if [ "$(id -u)" = "0" ]; then
        "$@"
    elif command -v sudo >/dev/null 2>&1; then
        if [ -t 0 ]; then sudo "$@"; else sudo -n "$@"; fi
    else
        return 1
    fi
}

install_client_update_public_key() {
    local source="${SCREENTRA_CLIENT_UPDATE_PUBLIC_KEY_SOURCE:-$INSTALLER_DIR/screentra-cast-client-update.pub}"
    local target="/etc/screentra-cast/client-update-signing.pub"
    if [ -s "$source" ] && grep -q 'BEGIN PUBLIC KEY' "$source"; then
        if [ -s "$target" ] && ! cmp -s "$source" "$target"; then
            echo "ERROR: bundled client-update public key does not match the existing pinned key at $target." >&2
            return 1
        fi
        if [ ! -s "$target" ]; then
            run_privileged install -D -o root -g root -m 0644 "$source" "$target"
            echo "Installed pinned client-update public key at $target."
        else
            echo "Verified existing pinned client-update public key at $target."
        fi
    elif [ ! -s "$target" ] && [ -n "${SERVER_URL:-}" ] && [ -s "${RIPLEY_CA_CERT:-}" ]; then
        # First install without a bundled key: fetch the server's published key over TLS pinned to the server CA
        # the operator supplied (the same trust channel the installer itself came through), then pin it.
        local fetched
        fetched="$(mktemp)"
        if curl --fail --silent --show-error --max-time 20 --proto '=https' --tlsv1.2 --cacert "$RIPLEY_CA_CERT" \
                -o "$fetched" "$SERVER_URL/install/screentra-cast-client-update.pub" \
            && grep -q 'BEGIN PUBLIC KEY' "$fetched" \
            && openssl pkey -pubin -in "$fetched" -noout >/dev/null 2>&1; then
            run_privileged install -D -o root -g root -m 0644 "$fetched" "$target"
            echo "Installed client-update public key from $SERVER_URL (verified over the server CA) at $target."
        else
            echo "WARNING: could not fetch the client-update public key from the server; client self-updates will remain disabled." >&2
        fi
        rm -f "$fetched"
    elif [ ! -s "$target" ]; then
        echo "WARNING: client-update public key is missing; client self-updates will remain disabled." >&2
    fi
}


install_kiosk_control_units() {
    # 0.1.13: the player services run with NoNewPrivileges, so `sudo systemctl restart` cannot work from
    # them.  They drop a request file instead; this root path unit restarts only screentra-cast-kiosk@0-7.
    local board_user="${SCREENTRA_BOARD_USER:-board}"
    printf 'd /run/screentra-cast/control 0770 root %s -\n' "$board_user" | run_privileged tee /etc/tmpfiles.d/screentra-cast-control.conf >/dev/null
    run_privileged systemd-tmpfiles --create /etc/tmpfiles.d/screentra-cast-control.conf || true
    run_privileged tee /usr/local/libexec/screentra-cast-kiosk-control >/dev/null <<'EOF_CONTROL'
#!/bin/sh
# Handle kiosk restart requests dropped by the player account (allowlisted: restart-kiosk@0..7).
for f in /run/screentra-cast/control/restart-kiosk@*; do
    [ -e "$f" ] || continue
    name="${f##*/}"; idx="${name#restart-kiosk@}"
    rm -f -- "$f"
    case "$idx" in [0-7]) systemctl restart "screentra-cast-kiosk@$idx.service" ;; esac
done
EOF_CONTROL
    run_privileged chmod 0755 /usr/local/libexec/screentra-cast-kiosk-control
    run_privileged tee /etc/systemd/system/screentra-cast-kiosk-control.service >/dev/null <<'EOF_CONTROL'
[Unit]
Description=Screentra Cast kiosk restart requests
[Service]
Type=oneshot
ExecStart=/usr/local/libexec/screentra-cast-kiosk-control
EOF_CONTROL
    run_privileged tee /etc/systemd/system/screentra-cast-kiosk-control.path >/dev/null <<'EOF_CONTROL'
[Unit]
Description=Watch for Screentra Cast kiosk restart requests
[Path]
PathExistsGlob=/run/screentra-cast/control/restart-kiosk@*
[Install]
WantedBy=multi-user.target
EOF_CONTROL
    run_privileged systemctl daemon-reload
    run_privileged systemctl enable --now screentra-cast-kiosk-control.path || echo "WARNING: kiosk control path unit could not be enabled." >&2
}

install_screentra_cast_service() {
    echo "Installing screentra-cast-kiosk@.service..."
    # Stage in a root-owned temporary directory; never use a predictable /tmp
    # pathname for a file that will be installed by root.
    local stage_dir
    stage_dir="$(run_privileged mktemp -d /run/screentra-cast-installer.XXXXXX)"
    run_privileged chmod 0700 "$stage_dir"
    local unit_src="$stage_dir/screentra-cast-kiosk@.service"
    run_privileged tee "$unit_src" > /dev/null <<'EOF_UNIT'
[Unit]
Description=Screentra Cast Kiosk Display %i
After=network-online.target
Wants=network-online.target
StartLimitIntervalSec=0

[Service]
Type=simple
User=root
StandardInput=null
StandardOutput=journal
StandardError=journal
PrivateTmp=yes
ProtectSystem=full
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
ProtectKernelLogs=yes
LockPersonality=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK
ExecStart=/usr/local/bin/screentra-kiosk.sh
Restart=always
RestartSec=5
# RestartSteps and RestartMaxDelaySec require systemd 254 or newer.
RestartSteps=6
RestartMaxDelaySec=300
# Actor-triggered kiosk refreshes terminate this wrapper with SIGTERM. Treat
# that controlled handoff as a successful stop rather than a crash.
SuccessExitStatus=143 SIGTERM
Environment=HOME=__SCREENTRA_BOARD_HOME__
# The launcher selects the GLES2 workaround only for AMD amdgpu hardware.
# Other devices use wlroots' default renderer unless explicitly overridden.
Environment=SCREENTRA_DISPLAY_INDEX=%i
Environment=SCREENTRA_RENDER_BASE_PORT=3900
Environment=SCREENTRA_RENDERER_URL=http://127.0.0.1:3900/
# Use the local renderer capability exchange, then redirect to the canonical
# server player so physical displays use the same fonts and sizing as Preview.
# RTSP layouts remain on the local cached renderer path.
Environment=SCREENTRA_LIVE_PLAYER_REDIRECT=1
Environment=SCREENTRA_BOARD_USER=__SCREENTRA_BOARD_USER__

[Install]
WantedBy=multi-user.target
EOF_UNIT
    local board_user="${SCREENTRA_BOARD_USER:-board}"
    if [[ ! "$board_user" =~ ^[a-z_][a-z0-9_-]*$ ]]; then
        echo "ERROR: invalid SCREENTRA_BOARD_USER for kiosk unit: $board_user" >&2
        return 1
    fi
    local board_home="$PLAYER_HOME"
    if [[ ! "$board_home" =~ ^[A-Za-z0-9_./-]+$ ]]; then
        echo "ERROR: invalid PLAYER_HOME for kiosk unit: $board_home" >&2
        return 1
    fi
    run_privileged sed -i -e "s|__SCREENTRA_BOARD_HOME__|$board_home|g" -e "s|__SCREENTRA_BOARD_USER__|$board_user|g" "$unit_src"
    if run_privileged grep -q '__SCREENTRA_BOARD_' "$unit_src"; then
        echo "ERROR: kiosk unit contains unresolved board placeholders" >&2
        return 1
    fi
    # Copy kiosk script from install dir (bundled by build-installer.py as static file)
    run_privileged install -m 0755 "$INSTALL_DIR/screentra-kiosk.sh" /usr/local/bin/screentra-kiosk.sh
    # Rotate by size, not by day: `size` rotates as soon as a log passes 50M whenever logrotate runs, and the hourly
    # timer below makes that check happen every hour (the distro's logrotate timer only runs daily). copytruncate
    # because the kiosk children keep the file open through >> redirects; `create` is ignored with copytruncate, so
    # it is not listed (the log keeps its 0640 root mode).
    run_privileged tee /etc/logrotate.d/screentra-cast-kiosk >/dev/null <<'EOF_LOGROTATE'
/var/log/screentra-cast/*.log {
    size 50M
    rotate 7
    maxage 14
    missingok
    notifempty
    compress
    delaycompress
    copytruncate
}
EOF_LOGROTATE
    run_privileged chmod 0644 /etc/logrotate.d/screentra-cast-kiosk
    local logrotate_bin
    logrotate_bin="$(command -v logrotate 2>/dev/null || true)"
    if [ -n "$logrotate_bin" ]; then
        run_privileged tee /etc/systemd/system/screentra-cast-logrotate.service >/dev/null <<EOF_LOGROTATE_SERVICE
[Unit]
Description=Rotate Screentra Cast kiosk logs by size

[Service]
Type=oneshot
ExecStart=$logrotate_bin /etc/logrotate.d/screentra-cast-kiosk
EOF_LOGROTATE_SERVICE
        run_privileged tee /etc/systemd/system/screentra-cast-logrotate.timer >/dev/null <<'EOF_LOGROTATE_TIMER'
[Unit]
Description=Hourly size check for Screentra Cast kiosk logs

[Timer]
OnCalendar=hourly
RandomizedDelaySec=300
Persistent=true

[Install]
WantedBy=timers.target
EOF_LOGROTATE_TIMER
        run_privileged chmod 0644 /etc/systemd/system/screentra-cast-logrotate.service /etc/systemd/system/screentra-cast-logrotate.timer
    else
        echo "WARNING: logrotate is not installed; /var/log/screentra-cast/kiosk.log will not be rotated."
    fi
    # Install and enable the systemd unit
    run_privileged install -m 0644 "$unit_src" /etc/systemd/system/screentra-cast-kiosk@.service
    run_privileged systemctl daemon-reload
    if [ -n "$logrotate_bin" ]; then
        run_privileged systemctl enable --now screentra-cast-logrotate.timer >/dev/null 2>&1 \
            || echo "WARNING: could not enable screentra-cast-logrotate.timer; kiosk.log rotation falls back to the distro's daily logrotate."
    fi
    if ! run_privileged systemctl enable --now screentra-cast-kiosk@0.service; then
        echo "WARNING: could not start screentra-cast-kiosk@0.service from this session; it remains enabled for the next physical seat login."
    fi
    run_privileged rm -rf -- "$stage_dir"
    echo "screentra-cast-kiosk@.service installed and enabled."
}
# Install a root-owned update verifier. The unprivileged actor may only create
# a bounded request marker; it cannot choose the server, URL, signature key, or
# executable that root will run.
install_root_verified_updater() {
    local board_user="${SCREENTRA_BOARD_USER:-board}"
    local update_dir="/var/lib/screentra-cast/update"
    local request_file="$update_dir/request"
    local UPDATE_REQUEST_FILE="$request_file"
    local result_file="$update_dir/result.json"
    local UPDATER_SCRIPT="/usr/local/libexec/screentra-cast-client-updater.py"
    local updater_env="/etc/screentra-cast/client-update.env"
    local updater_unit="/etc/systemd/system/screentra-client-updater.service"
    local updater_path="/etc/systemd/system/screentra-client-updater.path"
    local digest_file="/etc/screentra-cast/client-update.sha256"
    run_privileged install -d -o root -g "$board_user" -m 0730 /var/lib/screentra-cast "$update_dir"
    run_privileged install -d -o root -g root -m 0755 /usr/local/libexec /etc/screentra-cast
    run_privileged touch "$result_file"
    run_privileged chown root:"$board_user" "$result_file"
    run_privileged chmod 0660 "$result_file"
    run_privileged tee "$updater_env" >/dev/null <<EOF_UPDATE_ENV
SERVER_URL=$SERVER_URL
CLIENT_ID=$CLIENT_ID
INSTALL_DIR=$INSTALL_DIR
CA_FILE=$INSTALL_DIR/screentra-cast-signage-ca.crt
AUTH_TOKEN_FILE=$CLIENT_AUTH_TOKEN_FILE
PUBLIC_KEY_FILE=/etc/screentra-cast/client-update-signing.pub
DIGEST_FILE=$digest_file
REQUEST_FILE=$request_file
RESULT_FILE=$result_file
EOF_UPDATE_ENV
    run_privileged chmod 0600 "$updater_env"
    run_privileged tee "$UPDATER_SCRIPT" >/dev/null <<'PY_UPDATER'
#!/usr/bin/env python3
import hashlib
import json
import os
import pathlib
import re
import ssl
import subprocess
import tempfile
import time
import urllib.parse
import urllib.request

MAX_MANIFEST = 64 * 1024
MAX_INSTALLER = 16 * 1024 * 1024
MAX_SIGNATURE = 16 * 1024
EXPECTED_ARTIFACT_PATH = '/install/player-client.sh'
EXPECTED_SIGNATURE_PATH = '/install/player-client.sh.sig'


def same_origin(server: str, candidate: str) -> bool:
    base = urllib.parse.urlparse(server)
    parsed = urllib.parse.urlparse(candidate)
    return (parsed.scheme, parsed.hostname, parsed.port or (443 if parsed.scheme == 'https' else 80)) == (
        base.scheme, base.hostname, base.port or (443 if base.scheme == 'https' else 80)
    )


def bounded_read(response, limit: int) -> bytes:
    data = response.read(limit + 1)
    if len(data) > limit:
        raise RuntimeError('update response exceeded its size limit')
    return data


def bounded_read_text(path: pathlib.Path, limit: int, encoding: str = 'utf-8') -> str:
    with path.open('rb') as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise RuntimeError('local update file exceeded its size limit')
    return data.decode(encoding)


def bounded_read_file(path: pathlib.Path, limit: int) -> bytes:
    with path.open('rb') as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise RuntimeError('local update file exceeded its size limit')
    return data


def write_result(result_file: pathlib.Path, result: dict) -> None:
    temporary = result_file.with_name('.result.tmp')
    temporary.write_text(json.dumps(result, separators=(',', ':'))[:8192] + '\n', encoding='utf-8')
    temporary.chmod(0o660)
    os.replace(temporary, result_file)


def main() -> int:
    server = os.environ['SERVER_URL'].rstrip('/')
    client_id = os.environ['CLIENT_ID']
    install_dir = pathlib.Path(os.environ['INSTALL_DIR'])
    ca_file = pathlib.Path(os.environ['CA_FILE'])
    auth_token_file = pathlib.Path(os.environ['AUTH_TOKEN_FILE'])
    public_key_file = pathlib.Path(os.environ['PUBLIC_KEY_FILE'])
    digest_file = pathlib.Path(os.environ['DIGEST_FILE'])
    request_file = pathlib.Path(os.environ['REQUEST_FILE'])
    result_file = pathlib.Path(os.environ['RESULT_FILE'])
    if not server.startswith('https://'):
        raise RuntimeError('remote update requires HTTPS')
    if not ca_file.is_file() or not public_key_file.is_file() or not auth_token_file.is_file():
        raise RuntimeError('trusted update material is missing')
    if not request_file.is_file():
        raise RuntimeError('update request marker is missing')
    marker = json.loads(bounded_read_text(request_file, 4096))
    if not isinstance(marker, dict) or set(marker) - {'requested_at', 'client_id', 'reason'}:
        raise RuntimeError('update request marker is invalid')
    token = bounded_read_text(auth_token_file, 512).strip()
    if not token or len(token) > 512:
        raise RuntimeError('client token is invalid')
    current = bounded_read_text(digest_file, 128, 'ascii').strip() if digest_file.is_file() else ''
    if current and (len(current) != 64 or any(c not in '0123456789abcdef' for c in current.lower())):
        current = ''
    # The installed release (0.1.13-rc.3, from the VERSION file this installer stamped) lets the server compare full
    # SemVer and refuse to walk a newer client back to an older installer.
    version_file = install_dir / 'VERSION'
    current_version = bounded_read_text(version_file, 128, 'ascii').strip() if version_file.is_file() else ''
    if not re.fullmatch(r'[A-Za-z0-9._+-]{1,64}', current_version):
        current_version = ''
    check_url = server + '/api/clients/' + urllib.parse.quote(client_id, safe='') + '/update-check?current_sha256=' + urllib.parse.quote(current, safe='') + (('&current_version=' + urllib.parse.quote(current_version, safe='')) if current_version else '')
    context = ssl.create_default_context(cafile=str(ca_file))
    headers = {'X-SCREENTRA-CLIENT-TOKEN': token, 'Accept': 'application/json'}
    request = urllib.request.Request(check_url, headers=headers)
    with urllib.request.urlopen(request, context=context, timeout=30) as response:
        manifest = json.loads(bounded_read(response, MAX_MANIFEST).decode('utf-8'))
    if not isinstance(manifest, dict) or not manifest.get('update_required'):
        request_file.unlink(missing_ok=True)
        write_result(result_file, {'ok': True, 'updated': False, 'checked_at': time.time()})
        return 0
    artifact_url = urllib.parse.urljoin(server + '/', str(manifest.get('artifact_url', '')))
    signature_url = urllib.parse.urljoin(server + '/', str(manifest.get('signature_url', '')))
    expected_path: str = '/install/player-client.sh'
    # The server answers with root-relative paths ("/install/player-client.sh"); check the joined URL, which stays
    # foreign when the answer names another host (urljoin keeps an absolute URL as is). Checking the raw value rejected
    # every legitimate answer, so the normal client update path never worked (0.1.13).
    if not same_origin(server, artifact_url) or urllib.parse.urlparse(artifact_url).path != expected_path:
        raise RuntimeError('update artifact origin or path is invalid')
    if not same_origin(server, signature_url) or urllib.parse.urlparse(signature_url).path != EXPECTED_SIGNATURE_PATH:
        raise RuntimeError('update signature origin or path is invalid')
    expected_sha = str(manifest.get('sha256', '')).lower()
    if len(expected_sha) != 64 or any(c not in '0123456789abcdef' for c in expected_sha):
        raise RuntimeError('update digest is invalid')
    with tempfile.TemporaryDirectory(prefix='screentra-client-update-', dir='/var/lib/screentra-cast/update') as temp:
        installer = pathlib.Path(temp) / 'player-client.sh'
        signature = pathlib.Path(temp) / 'player-client.sh.sig'
        with urllib.request.urlopen(urllib.request.Request(artifact_url, headers=headers), context=context, timeout=30) as response:
            installer.write_bytes(bounded_read(response, MAX_INSTALLER))
        with urllib.request.urlopen(urllib.request.Request(signature_url, headers=headers), context=context, timeout=30) as response:
            signature.write_bytes(bounded_read(response, MAX_SIGNATURE))
        actual_sha = hashlib.sha256(bounded_read_file(installer, MAX_INSTALLER)).hexdigest()
        if actual_sha != expected_sha:
            raise RuntimeError('update digest verification failed')
        verify = subprocess.run(["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", str(public_key_file), "-sigfile", str(signature), "-in", str(installer)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=20)
        if verify.returncode != 0:
            raise RuntimeError('update signature verification failed')
        installer.chmod(0o700)
        environment = os.environ.copy()
        environment.update({'SCREENTRA_SERVER_URL': server, 'RIPLEY_CLIENT_ID': client_id, 'SCREENTRA_CLIENT_DIR': str(install_dir)})
        completed = subprocess.run(['/bin/bash', str(installer)], env=environment, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=300)
        if completed.returncode != 0:
            raise RuntimeError('verified installer failed')
        digest_file.parent.mkdir(parents=True, exist_ok=True)
        digest_file.write_text(actual_sha + '\n', encoding='ascii')
        digest_file.chmod(0o644)
    request_file.unlink(missing_ok=True)
    write_result(result_file, {'ok': True, 'updated': True, 'sha256': expected_sha, 'updated_at': time.time()})
    return 0


if __name__ == '__main__':
    try:
        raise SystemExit(main())
    except Exception as exc:
        try:
            write_result(pathlib.Path(os.environ['RESULT_FILE']), {'ok': False, 'error': str(exc)[:400]})
        finally:
            raise SystemExit(1)
PY_UPDATER
    run_privileged chmod 0750 "$UPDATER_SCRIPT"
    run_privileged chown root:root "$UPDATER_SCRIPT"
    run_privileged tee "$updater_unit" >/dev/null <<EOF_UPDATER_UNIT
[Unit]
Description=Screentra Cast root-verified client updater
After=network-online.target
Wants=network-online.target

[Service]
Type=oneshot
User=root
EnvironmentFile=$updater_env
ExecStart=$UPDATER_SCRIPT
EOF_UPDATER_UNIT
    run_privileged tee "$updater_path" >/dev/null <<EOF_UPDATER_PATH
[Unit]
Description=Watch for Screentra Cast client update requests

[Path]
PathExists=$UPDATE_REQUEST_FILE
Unit=screentra-client-updater.service

[Install]
WantedBy=multi-user.target
EOF_UPDATER_PATH
    run_privileged chmod 0644 "$updater_unit" "$updater_path"
    run_privileged systemctl daemon-reload
    run_privileged systemctl enable --now screentra-client-updater.path
}
# ── Create the appliance board user ───────────────────────────────────────────
# The board user runs the display compositor (sway) and renderer.
create_board_user() {
    local board_user="${SCREENTRA_BOARD_USER:-board}"
    local board_home="/home/$board_user"
    if id "$board_user" &>/dev/null; then
        echo "[board] user already exists"
    else
        echo "[board] creating board user..."
        run_privileged useradd --create-home --home-dir "$board_home" --shell /bin/bash "$board_user"
    fi
    if [ ! -d "$board_home" ]; then
        run_privileged mkdir -p "$board_home"
    fi
    run_privileged install -d -o "$board_user" -g "$board_user" -m 0755 "$board_home"
    run_privileged usermod -aG video,render,input,tty,audio "$board_user" 2>/dev/null || true
    run_privileged gpasswd -d "$board_user" sudo 2>/dev/null || true
    # Grant only the device-control commands used by the actor. Do not add the
    # player account to sudo or grant unrestricted NOPASSWD access.
    # sudo-rs (Ubuntu 26.04's default sudo) rejects wildcards in command arguments, so the kiosk units are
    # enumerated (displays 0-7) instead of `screentra-cast-kiosk@*.service`.
    local kiosk_cmds="" idx action
    for idx in 0 1 2 3 4 5 6 7; do
        for action in start stop restart try-restart "disable --now" is-active; do
            kiosk_cmds="$kiosk_cmds, /usr/bin/systemctl $action screentra-cast-kiosk@$idx.service"
        done
    done
    printf 'Cmnd_Alias SCREENTRA_DEVICE_CONTROL = /usr/bin/ddcutil, /usr/bin/cec-client%s, /usr/bin/systemctl reboot, /usr/sbin/reboot\n%s ALL=(root) NOPASSWD: SCREENTRA_DEVICE_CONTROL\n' \
        "$kiosk_cmds" "$board_user" | run_privileged tee /etc/sudoers.d/"$board_user" > /dev/null
    run_privileged chmod 0440 /etc/sudoers.d/"$board_user" 2>/dev/null || true
    if command -v visudo >/dev/null 2>&1 && ! run_privileged visudo -cf /etc/sudoers.d/"$board_user" >/dev/null 2>&1; then
        echo "WARNING: sudo rejected /etc/sudoers.d/$board_user; device control falls back to the kiosk control units." >&2
    fi
    # Chrome and the user services need these to belong to the player account (a root-owned ~/.config crashed
    # the browser on Ubuntu 26.04).
    run_privileged install -d -o "$board_user" -g "$board_user" -m 0755 "$board_home/.config" "$board_home/.local" "$board_home/.local/share" "$board_home/.local/state"
    run_privileged chown "$board_user:$board_user" "$board_home/.config" "$board_home/.local"
    run_privileged chown -R "$board_user:$board_user" "$INSTALL_DIR"
    echo "[board] board user ready at $board_home"
}



is_ssh_session_quiet() {
    if is_ssh_session; then
        echo "Detected SSH session (SSH_CONNECTION=${SSH_CONNECTION:-unset})."
        echo "Install will configure the kiosk as a system-level service so a real TTY"
        echo "or systemd-logind can take over the display. The current SSH session will"
        echo "not display the kiosk; use the editor to verify the client and then start"
        echo "the seat service from a real TTY or via 'sudo systemctl start screentra-cast-kiosk@0.service'."
    fi
}
# Detect the host OS. Sets $OS_ID, $OS_VERSION_ID, $OS_PRETTY, $OS_FAMILY
# (debian, ubuntu, fedora, arch, alpine, rhel, suse, other).
detect_os() {
    OS_ID=""
    OS_VERSION_ID=""
    OS_PRETTY=""
    OS_FAMILY="other"
    OS_PKG=""
    OS_REQUIRES_SUDO_UPDATE=0
    if [ -r /etc/os-release ]; then
        # shellcheck disable=SC1091
        . /etc/os-release
        OS_ID="${ID:-}"
        OS_VERSION_ID="${VERSION_ID:-}"
        OS_PRETTY="${PRETTY_NAME:-${ID:-}}"
    fi
    case "$OS_ID" in
        debian|raspbian|linuxmint|pop|elementary|zorin|kali|ubuntu)
            OS_FAMILY="debian"
            OS_PKG="apt-get"
            ;;
        fedora|nobara)
            OS_FAMILY="fedora"
            OS_PKG="dnf"
            ;;
        rhel|centos|rocky|almalinux|ol)
            OS_FAMILY="rhel"
            OS_PKG="yum"
            ;;
        arch|manjaro|endeavouros)
            OS_FAMILY="arch"
            OS_PKG="pacman"
            ;;
        alpine)
            OS_FAMILY="alpine"
            OS_PKG="apk"
            ;;
        opensuse*|sles)
            OS_FAMILY="suse"
            OS_PKG="zypper"
            ;;
        *)
            OS_FAMILY="other"
            ;;
    esac
    echo "Detected OS: ${OS_PRETTY:-unknown} (id=${OS_ID:-?}, version=${OS_VERSION_ID:-?}, family=${OS_FAMILY}, pkg=${OS_PKG:-none})"
}

# Map of additional packages required for the kiosk, by OS family.
# python3 is required by the heartbeat/renderer/actor — handled separately.
# Browser,  seat, seatd, and TLS tools are what we need to install.
required_packages() {
    case "$OS_FAMILY" in
        debian)
            # python3, sudo, curl, wget, openssl, ca-certificates, dbus, logind
            # display:  (only supported kiosk compositor) + sway (for wlr-randr)
            # browser: chromium
            # 0.1.13: the browser (chromium / chromium-browser / google-chrome) is detected separately and
            # distro-specific extras (firmware-amd-graphics is Debian-only) are optional_packages.
            echo "python3 python3-venv sudo curl wget openssl ca-certificates dbus libnss3-tools sway seatd ffmpeg fonts-noto-color-emoji"
            ;;
        fedora|rhel)
            echo "python3 sudo curl wget openssl ca-certificates dbus nss-tools  seatd chromium ffmpeg"
            ;;
        arch)
            echo "python sudo curl wget openssl ca-certificates dbus nss  seatd chromium ffmpeg"
            ;;
        alpine)
            echo "python3 sudo curl wget openssl ca-certificates dbus  seatd chromium ffmpeg"
            ;;
        suse)
            echo "python3 sudo curl wget openssl ca-certificates dbus libnss3-tools  seatd chromium ffmpeg"
            ;;
        *)
            echo ""
            ;;
    esac
}

# Best-effort extras: installed one by one when the distribution has them, never fatal.
optional_packages() {
    case "$OS_FAMILY" in
        debian) echo "wlrctl ddcutil cec-utils mesa-va-drivers vainfo firmware-amd-graphics" ;;
        *) echo "" ;;
    esac
}

# Find a Chromium-family browser binary (Debian: chromium; Ubuntu: chromium-browser snap or Google Chrome).
find_kiosk_browser() {
    local b
    for b in chromium chromium-browser google-chrome-stable google-chrome; do
        if command -v "$b" >/dev/null 2>&1; then command -v "$b"; return 0; fi
    done
    return 1
}

# A stale installer-media entry ("deb cdrom:...") makes `apt-get update` fail on fresh installs; disable it.
disable_stale_cdrom_sources() {
    [ -f /etc/apt/sources.list ] || return 0
    if grep -Eq '^[[:space:]]*deb[[:space:]]+cdrom:' /etc/apt/sources.list; then
        run_privileged sed -i -E 's/^([[:space:]]*deb[[:space:]]+cdrom:)/# disabled by screentra-cast installer: \1/' /etc/apt/sources.list || true
        echo "Disabled stale cdrom apt source in /etc/apt/sources.list."
    fi
}

ensure_kiosk_browser() {
    if find_kiosk_browser >/dev/null; then
        echo "Kiosk browser: $(find_kiosk_browser)"
        return 0
    fi
    case "$OS_PKG" in
        apt-get)
            run_privileged apt-get install -y chromium 2>/dev/null \
                || run_privileged apt-get install -y chromium-browser 2>/dev/null || true ;;
        dnf|yum) run_privileged $OS_PKG install -y chromium || true ;;
        pacman) run_privileged pacman -Sy --noconfirm chromium || true ;;
        apk) run_privileged apk add chromium || true ;;
        zypper) run_privileged zypper --non-interactive install chromium || true ;;
    esac
    if find_kiosk_browser >/dev/null; then
        echo "Kiosk browser: $(find_kiosk_browser)"
    else
        echo "WARNING: no Chromium-family browser found. Install chromium or Google Chrome, then rerun the installer." >&2
    fi
}

# Install any missing required packages using the host package manager.
# Silent on success; prompts when interactive and requires elevation.
install_os_dependencies() {
    if [ -z "$OS_PKG" ]; then
        echo "Unknown OS family; skipping package install. Please install python3, a browser, and a Wayland seat manually."
        return 0
    fi
    local pkgs
    pkgs="$(required_packages)"
    [ -z "$pkgs" ] && return 0
    local missing=""
    local p
    for p in $pkgs; do
        if ! command -v "${p%%-*}" >/dev/null 2>&1 && ! dpkg -s "$p" >/dev/null 2>&1 && ! rpm -q "$p" >/dev/null 2>&1 && ! apk info -e "$p" >/dev/null 2>&1; then
            missing="$missing $p"
        fi
    done
    if [ -z "$missing" ]; then
        echo "All required packages already present."
        return 0
    fi
    echo "Missing packages:$missing"
    if [ -t 0 ] && [ -t 1 ]; then
        read -r -p "Install missing packages with $OS_PKG? [Y/n] " ans < /dev/tty || ans="y"
        case "$ans" in [nN]*) echo "Skipped. Install manually: $OS_PKG install$missing"; return 0;; esac
    fi
    case "$OS_PKG" in
        apt-get)
            disable_stale_cdrom_sources
            run_privileged apt-get update || echo "WARNING: apt-get update reported errors; continuing with the existing package lists." >&2
            run_privileged apt-get install -y $missing
            ;;
        dnf|yum)
            run_privileged $OS_PKG install -y $missing
            ;;
        pacman)
            run_privileged pacman -Sy --noconfirm $missing
            ;;
        apk)
            run_privileged apk add $missing
            ;;
        zypper)
            run_privileged zypper --non-interactive install $missing
            ;;
        *)
            echo "Unsupported package manager: $OS_PKG"
            return 1
            ;;
    esac
    echo "Installed:$missing"
}

install_optional_dependencies() {
    [ "$OS_PKG" = "apt-get" ] || return 0
    local p
    for p in $(optional_packages); do
        dpkg -s "$p" >/dev/null 2>&1 && continue
        if apt-cache show "$p" >/dev/null 2>&1; then
            run_privileged apt-get install -y "$p" >/dev/null 2>&1 || echo "NOTE: optional package $p could not be installed."
        fi
    done
}

# Device timezone: RIPLEY_TIMEZONE (e.g. America/New_York), else the server's timezone from /api/system/time,
# else leave it alone.  RIPLEY_TIMEZONE=keep skips this step.
configure_device_timezone() {
    local tz="${RIPLEY_TIMEZONE:-}"
    [ "$tz" = "keep" ] && return 0
    if [ -z "$tz" ] && [ -n "$SERVER_URL" ] && [ -s "${RIPLEY_CA_CERT:-}" ]; then
        tz="$(curl --fail --silent --max-time 10 --proto '=https' --cacert "$RIPLEY_CA_CERT" "$SERVER_URL/api/system/time" 2>/dev/null \
            | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d.get("timezone") or d.get("tz") or "")' 2>/dev/null || true)"
    fi
    case "$tz" in ''|*[!A-Za-z0-9/_+-]*) return 0 ;; esac
    if [ -e "/usr/share/zoneinfo/$tz" ] && command -v timedatectl >/dev/null 2>&1; then
        run_privileged timedatectl set-timezone "$tz" && echo "Device timezone set to $tz."
    fi
}


install_gpu_telemetry_dependencies() {
    # Best effort telemetry support for the local admin GPU card. We install
    # safe user-space discovery tools automatically, but we do NOT blindly
    # switch GPU drivers (especially NVIDIA) because that can break Wayland.
    [ -z "${OS_PKG:-}" ] && return 0
    local gpu_lines vendors pkgs missing p
    gpu_lines="$( (command -v lspci >/dev/null 2>&1 && lspci -nn | grep -Ei 'VGA compatible controller|3D controller|Display controller') || true )"
    vendors="$(printf '%s\n' "$gpu_lines" | tr '[:upper:]' '[:lower:]')"
    # If pciutils/lspci is not installed yet, fall back to DRM PCI vendor IDs.
    for vf in /sys/class/drm/card*/device/vendor; do
        [ -r "$vf" ] || continue
        case "$(read_bounded_file "$vf" 128 2>/dev/null | tr '[:upper:]' '[:lower:]')" in
            0x10de) vendors="$vendors nvidia" ;;
            0x8086) vendors="$vendors intel" ;;
            0x1002|0x1022) vendors="$vendors amd" ;;
        esac
    done
    pkgs=""
    case "$OS_FAMILY" in
        debian)
            pkgs="pciutils mesa-utils"
            if printf '%s' "$vendors" | grep -q 'intel'; then pkgs="$pkgs intel-gpu-tools"; fi
            if printf '%s' "$vendors" | grep -Eq 'amd|ati|advanced micro devices'; then pkgs="$pkgs firmware-amd-graphics"; fi
            if printf '%s' "$vendors" | grep -q 'nvidia'; then
                if ! command -v nvidia-smi >/dev/null 2>&1; then
                    if apt-cache show nvidia-smi >/dev/null 2>&1; then
                        pkgs="$pkgs nvidia-smi"
                    else
                        echo "NOTE: NVIDIA GPU detected, but nvidia-smi package was not found in enabled APT repos."
                        echo "      GPU card will show basic/partial telemetry unless NVIDIA utilities are installed."
                        echo "      Avoid blindly installing proprietary NVIDIA drivers on signage players; test Wayland/ first."
                    fi
                fi
            fi
            ;;
        fedora|rhel)
            pkgs="pciutils mesa-utils"
            if printf '%s' "$vendors" | grep -q 'intel'; then pkgs="$pkgs intel-gpu-tools"; fi
            ;;
        arch)
            pkgs="pciutils mesa-utils"
            if printf '%s' "$vendors" | grep -q 'intel'; then pkgs="$pkgs intel-gpu-tools"; fi
            ;;
        suse)
            pkgs="pciutils Mesa-demo-x"
            ;;
        alpine)
            pkgs="pciutils mesa-demos"
            ;;
        *) return 0 ;;
    esac
    missing=""
    for p in $pkgs; do
        case "$OS_PKG" in
            apt-get) dpkg -s "$p" >/dev/null 2>&1 || missing="$missing $p" ;;
            dnf|yum) rpm -q "$p" >/dev/null 2>&1 || missing="$missing $p" ;;
            pacman) pacman -Q "$p" >/dev/null 2>&1 || missing="$missing $p" ;;
            apk) apk info -e "$p" >/dev/null 2>&1 || missing="$missing $p" ;;
            zypper) rpm -q "$p" >/dev/null 2>&1 || missing="$missing $p" ;;
        esac
    done
    [ -z "$missing" ] && { echo "GPU telemetry packages already present or not needed."; return 0; }
    echo "Installing GPU telemetry/helper packages:$missing"
    case "$OS_PKG" in
        apt-get) run_privileged apt-get update; run_privileged apt-get install -y $missing || echo "WARNING: some GPU telemetry packages failed to install: $missing" ;;
        dnf|yum) run_privileged $OS_PKG install -y $missing || echo "WARNING: some GPU telemetry packages failed to install: $missing" ;;
        pacman) run_privileged pacman -Sy --noconfirm $missing || echo "WARNING: some GPU telemetry packages failed to install: $missing" ;;
        apk) run_privileged apk add $missing || echo "WARNING: some GPU telemetry packages failed to install: $missing" ;;
        zypper) run_privileged zypper --non-interactive install $missing || echo "WARNING: some GPU telemetry packages failed to install: $missing" ;;
    esac
}

# Make sure dbus is up — required for logind and chromium.
ensure_dbus() {
    if pgrep -x dbus-daemon >/dev/null 2>&1; then return 0; fi
    if [ -x /run/dbus ]; then return 0; fi
    if command -v systemctl >/dev/null 2>&1; then
        run_privileged systemctl enable --now dbus.service >/dev/null 2>&1 || true
    fi
}

# Record detected OS for later diagnostics (preflight uses this).
write_os_marker() {
    cat > "$INSTALL_DIR/os-info" <<EOF
id=${OS_ID}
version_id=${OS_VERSION_ID}
pretty=${OS_PRETTY}
family=${OS_FAMILY}
pkg=${OS_PKG}
detected_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
EOF
}

install_screentra_ca_trust() {
    local ca_file="$INSTALL_DIR/screentra-cast-signage-ca.crt"
    local installed=0
    echo "Installing Screentra Cast HTTPS trust anchor (operator-provided CA required)..."
    # Skip if the file already exists and looks like a valid PEM.
    if [ -s "$ca_file" ] && grep -q 'BEGIN CERTIFICATE' "$ca_file" 2>/dev/null; then
        echo "Screentra CA already present at $ca_file; skipping download."
    else
        local ca_source="${RIPLEY_CA_CERT:-${SCREENTRA_CA_CERT_SOURCE:-}}"
        if [ -n "$ca_source" ] && [ -s "$ca_source" ]; then
            install -m 0644 "$ca_source" "$ca_file"
            echo "Copied operator-provided Screentra Cast CA certificate to $ca_file"
        else
            echo "WARNING: no operator-provided CA certificate is available; refusing unverified CA bootstrap."
            echo "Set RIPLEY_CA_CERT or SCREENTRA_CA_CERT_SOURCE to the server CA before installing."
        fi
    fi
    if [ ! -s "$ca_file" ]; then
        echo "Screentra CA trust not installed: CA certificate unavailable."
        return 0
    fi
    if command -v update-ca-certificates >/dev/null 2>&1; then
        # Verify the file exists before we try to install it (the python
        # block above is best-effort and silently fails on TLS errors).
        if [ ! -s "$ca_file" ]; then
            echo "WARNING: CA file $ca_file is empty or missing; OS trust store not updated."
        elif run_privileged cp "$ca_file" /usr/local/share/ca-certificates/screentra-cast-signage-ca.crt && run_privileged update-ca-certificates; then
            if [ -f /usr/local/share/ca-certificates/screentra-cast-signage-ca.crt ]; then
                echo "Installed Screentra Cast CA into OS trust store."
                installed=1
            else
                echo "WARNING: update-ca-certificates ran but /usr/local/share/ca-certificates/screentra-cast-signage-ca.crt is missing; trust not added."
            fi
        else
            echo "WARNING: could not install Screentra Cast CA into OS trust store; run manually if browser trust is needed:"
            echo "  sudo cp '$ca_file' /usr/local/share/ca-certificates/screentra-cast-signage-ca.crt && sudo update-ca-certificates"
        fi
    fi
    if command -v certutil >/dev/null 2>&1; then
        # Chromium uses the NSS database for the display user. When this
        # installer is invoked through sudo, HOME points at /root, so writing
        # only the invoking user's NSS database leaves the board browser with
        # ERR_CERT_AUTHORITY_INVALID even though curl trusts the system CA.
        local board_user="${SCREENTRA_BOARD_USER:-board}"
        local board_home="/home/$board_user"
        local nss_dir="$board_home/.pki/nssdb"
        if id "$board_user" >/dev/null 2>&1 && [ -d "$board_home" ]; then
            run_privileged install -d -o "$board_user" -g "$board_user" -m 0700 "$board_home/.pki" "$nss_dir"
            if [ ! -f "$nss_dir/cert9.db" ]; then
                run_privileged runuser -u "$board_user" -- env HOME="$board_home" certutil -d "sql:$nss_dir" -N --empty-password </dev/null >/dev/null 2>&1 || true
            fi
            run_privileged runuser -u "$board_user" -- env HOME="$board_home" certutil -d "sql:$nss_dir" -D -n "Screentra Cast Signage Local CA" >/dev/null 2>&1 || true
            if run_privileged runuser -u "$board_user" -- env HOME="$board_home" certutil -d "sql:$nss_dir" -A -t "C," -n "Screentra Cast Signage Local CA" -i "$ca_file" >/dev/null 2>&1; then
                echo "Installed Screentra Cast CA into the board Chromium/Firefox NSS trust store."
                installed=1
            else
                echo "WARNING: board-user NSS CA install failed; Chromium may warn about the local HTTPS certificate."
            fi
        else
            echo "WARNING: board user/home unavailable; NSS CA install skipped."
        fi
    fi
    if [ "$installed" = "0" ]; then
        echo "Screentra CA saved to $ca_file but no system/NSS trust store was updated."
    fi
}

# Best-effort: auto-fix groups and seat so the kiosk browser can take
# over the display without the user having to know about seatd/logind.
ensure_user_groups() {
    # Required groups for the kiosk browser:
    #   tty   - open /dev/ttyN (PAM login on the seat service)
    #   video - access /dev/dri/card0 (DRM master)
    #   render- access /dev/dri/renderD128 (EGL/GLES2 hardware accel)
    #   input - read touch/tablet input devices
    local need_fix=0
    local missing=""
    for g in tty video render input; do
        if getent group "$g" >/dev/null 2>&1; then
            if ! id -nG "$USER" 2>/dev/null | tr ' ' '\n' | grep -qx "$g"; then
                missing="$missing $g"
                need_fix=1
            fi
        fi
    done
    # Optional seatd group; harmless if it doesn't exist.
    if getent group seat >/dev/null 2>&1; then
        if ! id -nG "$USER" 2>/dev/null | tr ' ' '\n' | grep -qx seat; then
            missing="$missing seat"
            need_fix=1
        fi
    fi
    if [ "$need_fix" = "1" ]; then
        echo
        echo "Your user is missing these groups required for the kiosk browser:$missing"
        if [ -t 0 ] && [ -t 1 ]; then
            read -r -p "Add your user to these groups now? [Y/n] " ans < /dev/tty || ans="y"
            case "$ans" in [nN]*) echo "Skipped. Re-run as root or with sudo usermod -aG$missing $USER when ready."; return 0;; esac
        fi
        # usermod -aG takes a single comma-separated group list. The original
        # implementation passed `$missing "$USER"` which usermod interpreted
        # as `usermod -aG <group1> <group2> ... <user>` and printed usage;
        # fix by collapsing missing into a single comma-joined argument.
        local missing_csv
        missing_csv="$(echo "$missing" | tr ' ' ',')"
        missing_csv="${missing_csv#,}"
        missing_csv="${missing_csv%,}"
        if run_privileged usermod -aG "$missing_csv" "$USER" 2>/dev/null; then
            echo "Added $USER to:$missing"
            echo "NOTE: groups update on next login. The kiosk service may still fail until you re-login."
            echo "If the kiosk still cannot open /dev/dri/renderD128, log out and back in (or reboot) so the new groups apply."
        else
            echo "WARNING: could not add groups automatically. Run as root: usermod -aG$missing $USER"
        fi
    fi
}

ensure_seat_daemon() {
    # Prefer logind (Debian default). Fall back to seatd.
    # Probe logind via loginctl rather than systemctl, because on Debian
    # systemd-logind is a D-Bus-activated daemon and 'systemctl is-active'
    # can report 'inactive' even when logind is healthy and managing sessions.
    local seat_ok=0
    if command -v loginctl >/dev/null 2>&1 && loginctl 2>/dev/null | grep -q . ; then seat_ok=1; fi
    if [ "$seat_ok" = "0" ] && pgrep -x seatd >/dev/null 2>&1; then seat_ok=1; fi
    if [ "$seat_ok" = "1" ]; then return 0; fi
    # No seat daemon — try to start one. Prefer logind if installed.
    if [ -x /lib/systemd/systemd-logind ] || [ -x /usr/lib/systemd/systemd-logind ] || systemctl list-unit-files systemd-logind.service >/dev/null 2>&1; then
        if run_privileged systemctl enable --now systemd-logind.service >/dev/null 2>&1; then
            sleep 1
            if command -v loginctl >/dev/null 2>&1 && loginctl 2>/dev/null | grep -q . ; then
                echo "Started systemd-logind for kiosk display takeover."
                return 0
            fi
        fi
    fi
    if command -v seatd >/dev/null 2>&1; then
        if run_privileged systemctl enable --now seatd.service >/dev/null 2>&1; then
            sleep 1
            if pgrep -x seatd >/dev/null 2>&1; then
                echo "Started seatd for kiosk display takeover."
                return 0
            fi
        fi
    fi
    # Try installing seatd if apt is available.
    if command -v apt-get >/dev/null 2>&1; then
        if [ -t 0 ] && [ -t 1 ]; then
            read -r -p "No seat daemon running. Install seatd now? [Y/n] " ans < /dev/tty || ans="y"
            case "$ans" in [nN]*) echo "Skipped. Install logind or seatd before starting the kiosk browser."; return 0;; esac
        fi
        if run_privileged apt-get install -y seatd >/dev/null 2>&1 && run_privileged systemctl enable --now seatd.service >/dev/null 2>&1; then
            sleep 1
            if pgrep -x seatd >/dev/null 2>&1; then
                echo "Installed and started seatd."
                return 0
            fi
        fi
    fi
    echo "WARNING: no seat daemon (systemd-logind or seatd) running. The kiosk browser may fail to take over the display."
}

detect_os
VERSION="$CLIENT_VERSION"
install_os_dependencies
install_optional_dependencies
ensure_kiosk_browser
ensure_dbus

ensure_user_groups
ensure_seat_daemon
create_board_user

if [ -n "$DISCOVERED_CA_B64" ]; then
    discovered_ca_tmp="$(mktemp "$INSTALL_DIR/.discovered-ca.XXXXXX")"
    if printf '%s' "$DISCOVERED_CA_B64" | base64 --decode > "$discovered_ca_tmp" 2>/dev/null \
        && grep -q 'BEGIN CERTIFICATE' "$discovered_ca_tmp"; then
        install -m 0644 "$discovered_ca_tmp" "$INSTALL_DIR/screentra-cast-signage-ca.crt"
        echo "Saved discovered Screentra Cast CA trust anchor."
    fi
    rm -f "$discovered_ca_tmp"
fi
install_screentra_ca_trust
write_os_marker
export RIPLEY_CLIENT_DIR="$INSTALL_DIR"
export RIPLEY_SERVER_URL="$SERVER_URL"
export RIPLEY_CA_CERT="$INSTALL_DIR/screentra-cast-signage-ca.crt"
configure_device_timezone

# Display-governance runs LATER, after the heredoc that writes
# ripley-display-governance.py to disk. Done at the end of install.

cat > "$PREFLIGHT" <<'PY_PREFLIGHT'
#!/usr/bin/env python3
"""Screentra Cast client preflight checks.

Validates the local environment for running the player client:
- python3 OK
- systemd --user available
- display session (Wayland or X11)
- browser installed
- required group memberships
- writable runtime/cache dirs
- renderer port availability
"""
from __future__ import annotations


import os
import selectors
import shutil
import time
import ssl
import socket
import stat
import subprocess
import sys
import urllib.request
from urllib.parse import urlparse
from pathlib import Path


CHECKS: list[dict] = []


def _seat_service_running() -> bool:
    """Return True if the system-level labwc seat service is active for any display."""
    for idx in range(4):
        try:
            r = subprocess.run(
                ["systemctl", "--quiet", "is-active", f"screentra-cast-kiosk@{idx}.service"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=10,
            )
            if r.returncode == 0:
                return True
        except Exception:
            pass
    return False


def has_display_session(retries: int = 6, retry_delay: float = 1.0) -> tuple[bool, str]:
    """Detect an active Wayland/X11 session.

    Retries for `retries` * `retry_delay` seconds total, because the
    system-level labwc seat service may take a few seconds to start and
    create /run/user/UID/wayland-0. Also accepts a healthy seat service
    even before the socket exists, so installers running in the same
    tick that the seat is starting up still report success.
    """
    for attempt in range(max(1, retries)):
        wayland = os.environ.get("WAYLAND_DISPLAY")
        if wayland:
            return True, f"WAYLAND_DISPLAY={wayland}"
        xdg = os.environ.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}")
        try:
            socks = sorted(p.name for p in Path(xdg).glob("wayland-*") if p.name.startswith("wayland-"))
        except Exception:
            socks = []
        if socks:
            return True, f"WAYLAND_DISPLAY={socks[0]} (auto-detected)"
        if os.environ.get("DISPLAY"):
            return True, f"DISPLAY={os.environ['DISPLAY']}"
        if shutil.which("Xvfb") or shutil.which("xvfb-run"):
            return True, "xvfb-run available (headless kiosk mode)"
        # If the system-level labwc seat service is healthy, give it more time.
        if _seat_service_running():
            if attempt < retries - 1:
                time.sleep(retry_delay)
                continue
            # Final attempt: report the seat is running so the user knows
            # the Wayland socket just hasn't appeared yet.
            return True, "system-level screentra-cast-kiosk@.service active (wayland-0 socket pending)"
        if attempt < retries - 1:
            time.sleep(retry_delay)
    return False, "no Wayland/X11 display session detected (system-level screentra-cast-kiosk@.service is not active; install or start it from a TTY)"

def _ensure_real_directory(path: Path, create: bool = False) -> bool:
    absolute = Path(os.path.abspath(os.fspath(path)))
    current = Path(absolute.anchor)
    for part in absolute.parts[1:]:
        current /= part
        try:
            metadata = os.lstat(current)
        except FileNotFoundError:
            if not create:
                return False
            current.mkdir()
            metadata = os.lstat(current)
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
            raise ValueError('install directory is not a real directory')
    return True


def _read_real_file(path: Path, maximum: int = 256 * 1024) -> bytes:
    absolute = Path(os.path.abspath(os.fspath(path)))
    current = Path(absolute.anchor)
    for part in absolute.parts[1:]:
        current /= part
        metadata = os.lstat(current)
        if stat.S_ISLNK(metadata.st_mode):
            raise ValueError('CA path contains a symlink')
    descriptor = os.open(absolute, os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0))
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > maximum:
            raise ValueError('CA file is not bounded')
        data = os.read(descriptor, maximum + 1)
    finally:
        os.close(descriptor)
    if len(data) > maximum:
        raise ValueError('CA file exceeds its bound')
    return data


def tls_context():
    cafile = os.environ.get('SCREENTRA_CA_CERT') or os.environ.get('RIPLEY_CA_CERT') or str(Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt')
    if cafile and Path(cafile).exists():
        try:
            return ssl.create_default_context(
                cadata=_read_real_file(Path(cafile)).decode('utf-8')
            )
        except Exception as e:
            return None
    return None


def validate_server_url(server):
    parsed = urlparse((server or '').strip())
    if parsed.scheme not in ('https', 'http') or not parsed.hostname:
        raise ValueError('server URL must include an https:// origin')
    if parsed.scheme == 'http' and parsed.hostname not in ('127.0.0.1', 'localhost', '::1'):
        raise ValueError('non-loopback server URLs must use HTTPS')
    return parsed

def urlopen_ripley(req, timeout=10):
    kw = {'timeout': timeout}
    parsed = validate_server_url(req if isinstance(req, str) else req.full_url)
    if parsed.scheme == 'https':
        ctx = tls_context()
        if ctx is None:
            raise RuntimeError('Screentra Cast CA certificate is unavailable or invalid')
        kw['context'] = ctx
    return urllib.request.urlopen(req, **kw)


def add(name: str, ok: bool, detail: str = "", required: bool = True) -> None:
    CHECKS.append({"name": name, "ok": ok, "detail": detail, "required": required})


MAX_LOCAL_PROBE_OUTPUT_BYTES = 4096
MAX_ERROR_BYTES = 512


def _bound_local_probe_output(value: str) -> str:
    encoded = str(value).encode('utf-8', errors='replace')
    return encoded[:MAX_LOCAL_PROBE_OUTPUT_BYTES].decode('utf-8', errors='ignore')


def _run_bounded_probe(args, maximum=MAX_LOCAL_PROBE_OUTPUT_BYTES, timeout=3):
    process = None
    try:
        process = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        selector = selectors.DefaultSelector()
        output = bytearray()
        selector.register(process.stdout, selectors.EVENT_READ)
        deadline = time.monotonic() + timeout
        try:
            while selector.get_map():
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError('probe timed out')
                for key, _ in selector.select(remaining):
                    chunk = os.read(key.fileobj.fileno(), 8192)
                    if not chunk:
                        selector.unregister(key.fileobj)
                        key.fileobj.close()
                        continue
                    if len(output) + len(chunk) > maximum:
                        raise ValueError('probe output exceeded its limit')
                    output.extend(chunk)
        finally:
            selector.close()
        return process.wait(timeout=max(0.1, deadline - time.monotonic())), bytes(output)
    except Exception:
        if process is not None and process.poll() is None:
            process.kill()
            process.wait(timeout=1)
        return None, b''
    finally:
        if process is not None and process.stdout is not None:
            process.stdout.close()


def _bound_error(value: str) -> str:
    encoded = str(value).encode('utf-8', errors='replace')
    return encoded[:MAX_ERROR_BYTES].decode('utf-8', errors='ignore')


def run(cmd: str) -> str:
    commands = {
        "systemctl --user status >/dev/null 2>&1 && echo ok":
            ['systemctl', '--user', 'status'],
        'id -Gn': ['id', '-Gn'],
    }
    args = commands.get(cmd)
    if args is None:
        return ''
    try:
        returncode, raw = _run_bounded_probe(args)
        if returncode != 0:
            return ''
        output = _bound_local_probe_output(raw.decode('utf-8', errors='replace'))
        return output.strip()
    except Exception:
        return ''


def find_browser() -> str | None:
    for b in ("chromium", "chromium-browser", "google-chrome-stable", "google-chrome", "firefox-esr", "firefox"):
        if shutil.which(b):
            return b
    return None


def port_in_use(port: int) -> bool:
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            s.bind(("127.0.0.1", port))
            return False
    except OSError:
        return True


def main() -> int:
    add("python3", shutil.which("python3") is not None, sys.version.split()[0])
    add("curl/wget", shutil.which("curl") is not None or shutil.which("wget") is not None,
        "curl" if shutil.which("curl") else "wget" if shutil.which("wget") else "missing", required=False)
    add("systemctl --user", shutil.which("systemctl") is not None and bool(run("systemctl --user status >/dev/null 2>&1 && echo ok")),
        "systemd user manager running", required=False)

    ok, detail = has_display_session()
    add("display session", ok, detail)

    add("browser installed", find_browser() is not None, find_browser() or "no chromium/chrome/firefox", required=False)

    # Wayland kiosk compositor + output helper. Required for display takeover.
    add("sway (wayland compositor)", shutil.which("sway") is not None,
        shutil.which("sway") or "install sway for Wayland kiosk mode", required=True)
    add("wlr-randr (wayland output helper)", shutil.which("wlr-randr") is not None,
        shutil.which("wlr-randr") or "install wlr-randr (wlroots tools, ships with sway) for Wayland output discovery", required=False)

    # libinput / touch detection support
    add("/proc/bus/input/devices", os.path.exists("/proc/bus/input/devices"),
        "present" if os.path.exists("/proc/bus/input/devices") else "missing — touch device auto-detect unavailable", required=False)

    # Group memberships. Required for the kiosk to run.
    groups = run("id -Gn").split()
    needed = {"video", "render", "audio", "tty", "input"}
    missing = sorted(needed - set(groups))
    if missing:
        add("user groups", False,
            f"present={sorted(needed & set(groups))} missing={missing}",
            required=False)
        add("user groups fix", False,
            f"sudo usermod -aG {','.join(missing)} $USER  (then log out and back in)",
            required=False)
    else:
        add("user groups", True, f"present={sorted(needed & set(groups))}", required=False)

    # Live device access. /dev/dri/renderD128 is needed for EGL/GLES2. We do
    # NOT read from the device — render nodes use streaming IO that blocks
    # forever if no write side is active. `os.open` with O_NONBLOCK tells us
    # the kernel would let us in (permissions/group ok); that's all the
    # coverage we need for "is the device accessible to the kiosk browser".
    if Path("/dev/dri/renderD128").exists():
        try:
            import os as _os
            _fd = _os.open("/dev/dri/renderD128",
                           _os.O_RDWR | _os.O_NONBLOCK | _os.O_CLOEXEC)
            _os.close(_fd)
            add("/dev/dri/renderD128 readable", True, "openable", required=False)
        except PermissionError:
            add("/dev/dri/renderD128 readable", False, "Permission denied; user not in 'render' group", required=True)
        except Exception as e:
            add("/dev/dri/renderD128 readable", False, f"open failed: {e!r}", required=False)
    else:
        add("/dev/dri/renderD128 readable", True, "device not present (headless ok)", required=False)

    # Writable dirs
    install_dir = Path(os.environ.get("RIPLEY_CLIENT_DIR") or Path.home() / ".local/share/screentra-client")
    bin_dir = Path.home() / ".local/bin"
    systemd_user = Path.home() / ".config/systemd/user"
    try:
        _ensure_real_directory(install_dir, create=True)
        install_writable = os.access(install_dir, os.W_OK)
    except (OSError, ValueError):
        install_writable = False
    add("install dir", install_writable, str(install_dir))
    add("bin dir", os.access(bin_dir, os.W_OK) or os.access(bin_dir.parent, os.W_OK), str(bin_dir))
    add("systemd user dir", True, str(systemd_user))

    # Renderer port
    add("renderer port 3900", not port_in_use(3900), "free" if not port_in_use(3900) else "busy", required=False)

    # Server URL reachability
    server = os.environ.get("RIPLEY_SERVER_URL", "")
    if server:
        try:
            with urlopen_ripley(server.rstrip("/") + "/api/clients", timeout=5) as r:
                ok = r.status == 200
                detail = f"status {r.status}"
        except Exception as e:
            # /api/clients needs an admin session: a 401/403 answer still proves the server is up and TLS verified.
            code = getattr(e, "code", None)
            if code in (401, 403):
                ok, detail = True, f"status {code} (auth required; server answered)"
            else:
                ok, detail = False, _bound_error(str(e))
        add("server reachable", ok, f"{server} ({detail})")
    else:
        add("server url configured", False, "RIPLEY_SERVER_URL not set (will be sourced from install args or server file)", required=False)

    # Report
    blocking = [c for c in CHECKS if c["required"] and not c["ok"]]
    soft = [c for c in CHECKS if not c["required"] and not c["ok"]]

    print("Screentra Cast Player Preflight")
    print("-" * 60)
    for c in CHECKS:
        status = "PASS" if c["ok"] else ("FAIL" if c["required"] else "WARN")
        print(f"  [{status}] {c['name']:<24} {c['detail']}")

    if blocking:
        print()
        print("Blocking issues:")
        for c in blocking:
            print(f"  - {c['name']}: {c['detail']}")
        return 1
    if soft:
        print()
        print("Soft warnings (services can run, but some features may not work):")
        for c in soft:
            print(f"  - {c['name']}: {c['detail']}")
    print()
    print("Ready to install/enable services.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

PY_PREFLIGHT
chmod +x "$PREFLIGHT"
ln -sf "$PREFLIGHT" "$BIN_DIR/screentra-client-preflight"

mkdir -p "$INSTALL_DIR"
echo "$SERVER_URL" > "$INSTALL_DIR/server"

if [ ! -f "$CLIENT_ID_FILE" ]; then
  if [ -r /etc/machine-id ]; then
    machine_id="$(read_bounded_file /etc/machine-id 256 2>/dev/null || true)"
    if [ -n "$machine_id" ]; then
      printf 'ripley-%s\n' "$machine_id" > "$CLIENT_ID_FILE"
    else
      printf 'ripley-%s-%s\n' "$(hostname)" "$(date +%s)" > "$CLIENT_ID_FILE"
    fi
  else
    printf 'ripley-%s-%s\n' "$(hostname)" "$(date +%s)" > "$CLIENT_ID_FILE"
  fi
fi
CLIENT_ID="$(read_bounded_file "$CLIENT_ID_FILE" 256 2>/dev/null || true)"
if [[ ! "$CLIENT_ID" =~ ^[A-Za-z0-9._-]{1,256}$ ]]; then
  echo "ERROR: persisted client ID is missing or invalid." >&2
  exit 1
fi
CLIENT_AUTH_TOKEN_FILE="$INSTALL_DIR/client-auth-token"
if [ ! -s "$CLIENT_AUTH_TOKEN_FILE" ]; then
  umask 077
  python3 - <<'PY_TOKEN' > "$CLIENT_AUTH_TOKEN_FILE"
import secrets
print(secrets.token_urlsafe(48))
PY_TOKEN
fi
chmod 0600 "$CLIENT_AUTH_TOKEN_FILE"
install_client_update_public_key
install_root_verified_updater

cat > "$HEARTBEAT" <<'PY'
#!/usr/bin/env python3
"""Screentra Cast client/client heartbeat agent.

Posts system metrics to the Screentra Cast signage server so the Connected Clients panel
can show enrolled player uptime and usage.
"""
import argparse
import ctypes
import hashlib
import io
import json
import os
import posixpath
import re
import shutil
import selectors
import ssl
import socket
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.request
from urllib.parse import quote, urlparse
import importlib.util
import sys as _sys
_display_detect_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'screentra-display-detect.py')
_spec = importlib.util.spec_from_file_location('screentra_display_detect', _display_detect_path)
_mod = importlib.util.module_from_spec(_spec)
_sys.modules['screentra_display_detect'] = _mod
_spec.loader.exec_module(_mod)
detect_displays = _mod.detect_displays
_status_report_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'screentra-client-status-report-admission.py')
_status_report_spec = importlib.util.spec_from_file_location('screentra_client_status_report_admission', _status_report_path)
_status_report_mod = importlib.util.module_from_spec(_status_report_spec)
_sys.modules['screentra_client_status_report_admission'] = _status_report_mod
_status_report_spec.loader.exec_module(_status_report_mod)
validate_status_report = _status_report_mod.validate_status_report

from pathlib import Path

MAX_JSON_FILE_BYTES = 1 << 20
MAX_COMMAND_RESPONSE_BYTES = 64 * 1024
MAX_TEXT_RESPONSE_BYTES = 64 * 1024
MAX_PROC_METRICS_BYTES = 64 * 1024
# Keep the last-known-good layout indefinitely when the server reports no
# assignment.  This is intentionally temporary: a transient server/config
# race must never replace working signage with a no-layout screen.  A later
# assignment still replaces the cached layout normally; restore an explicit
# unassignment policy here when operators want that behavior again.
PRESERVE_CACHED_LAYOUT_ON_UNASSIGNED = True
# Retained for compatibility with diagnostics/tests that report the old
# confirmation interval; the temporary preserve policy above takes precedence.
LAYOUT_UNASSIGNED_GRACE_SECONDS = 120


def _read_bounded_local_text(path: str, maximum: int = MAX_PROC_METRICS_BYTES) -> str:
    with open(path, 'rb') as handle:
        return handle.read(maximum).decode('utf-8', errors='replace')


def _read_bounded_response(response, maximum):
    if isinstance(maximum, bool) or not isinstance(maximum, int) or maximum < 1:
        raise ValueError('response bound is invalid')
    data = response.read(maximum + 1)
    if not isinstance(data, (bytes, bytearray)) or len(data) > maximum:
        raise ValueError('server response exceeds its bound')
    return bytes(data).decode('utf-8')


def client_pairing_code(client_id):
    """Return the short physical-confirmation code for a client ID."""
    digest = hashlib.sha256(b'screentra-cast-pairing-v1\0' + str(client_id).encode('utf-8')).digest()
    return f'{int.from_bytes(digest[:4], "big") % 1_000_000:06d}'


def _read_json_file(path: Path, default):
    try:
        raw = _read_real_file(path)
        if len(raw) > MAX_JSON_FILE_BYTES:
            return default
        return _parse_server_json(raw.decode('utf-8'))
    except Exception:
        return default


def _atomic_write_text(path: Path, text: str, mode: int = 0o600) -> None:
    """Replace a cache JSON file atomically and keep it owner-readable."""
    _ensure_real_directory(path.parent, create=True)
    os.chmod(path.parent, 0o700)
    fd, temporary_name = tempfile.mkstemp(
        prefix=f'.{path.name}.', suffix='.tmp', dir=str(path.parent)
    )
    temporary = Path(temporary_name)
    try:
        with os.fdopen(fd, 'w', encoding='utf-8') as handle:
            handle.write(text)
        os.chmod(temporary, mode)
        os.replace(temporary, path)
        temporary = None
    finally:
        if temporary is not None:
            try:
                temporary.unlink()
            except FileNotFoundError:
                pass


def _atomic_write_text_if_changed(path: Path, text: str, mode: int = 0o600) -> bool:
    """Atomically replace a cache file only when its contents changed."""
    try:
        current = _read_real_file(
            path,
            max_bytes=max(MAX_JSON_FILE_BYTES, len(text.encode('utf-8'))),
        )
        if current == text.encode('utf-8'):
            return False
    except (FileNotFoundError, OSError, ValueError):
        pass
    _atomic_write_text(path, text, mode=mode)
    return True


def _write_status_report(path: Path, status):
    """Persist only a report admitted by the metadata-only status boundary."""
    validate_status_report(status)
    comparable = dict(status)
    comparable.pop('at', None)
    try:
        previous = _read_cache_json(path, {})
        if isinstance(previous, dict):
            previous_comparable = dict(previous)
            previous_comparable.pop('at', None)
            if previous_comparable == comparable:
                return False
    except (OSError, UnicodeError, ValueError, json.JSONDecodeError):
        pass
    _atomic_write_text(path, json.dumps(status, indent=2))
    return True


def _display_governance_count(which):
    """Read config.json and return the display-count governance value.

    `which` is 'installer' (always-defined, what the installer detected) or
    'override' (operator-set, may be None). Missing/corrupt config.json is
    treated as "0" / None — the heartbeat will publish zero and the server
    will leave the existing row's value alone (operator_set is preserved by
    the server-side UPSERT).
    """
    try:
        cfg_path = Path(os.environ.get('RIPLEY_CLIENT_DIR',
                   str(Path.home() / '.local/share/screentra-client'))) / 'config.json'
        if not cfg_path.exists():
            return None if which == 'override' else 0
        cfg = _read_json_file(cfg_path, {})
    except Exception:
        return None if which == 'override' else 0
    if which == 'installer':
        v = cfg.get('installer_detected_max_displays')
        return int(v) if v is not None else 0
    # override
    v = cfg.get('max_displays')
    return int(v) if v is not None else None


def _read_theme():
    """Read theme from localStorage-style client config JSON (set by admin UI)."""
    try:
        cfg_path = Path(os.environ.get('RIPLEY_CLIENT_CACHE_DIR',
                   str(Path.home() / '.local/share/screentra-client/cache'))) / 'client-config.json'
        if not cfg_path.exists():
            return None
        cfg = _read_json_file(cfg_path, {})
        theme = cfg.get('theme')
        return theme if theme in ('midnight', 'light', 'classic') else None
    except Exception:
        return None


def _touch_binding():
    try:
        cfg_path = Path(os.environ.get('RIPLEY_CLIENT_DIR',
                   str(Path.home() / '.local/share/screentra-client'))) / 'config.json'
        if not cfg_path.exists():
            return None
        cfg = _read_json_file(cfg_path, {})
        binding = cfg.get('touch_binding')
        return binding if isinstance(binding, dict) else None
    except Exception:
        return None


MAX_LOCAL_PROBE_OUTPUT_BYTES = 4096


def _bound_local_probe_output(value: str) -> str:
    encoded = str(value).encode('utf-8', errors='replace')
    return encoded[:MAX_LOCAL_PROBE_OUTPUT_BYTES].decode('utf-8', errors='ignore')


def _run_bounded_probe(args, maximum=MAX_LOCAL_PROBE_OUTPUT_BYTES, timeout=3):
    process = None
    try:
        process = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        selector = selectors.DefaultSelector()
        output = bytearray()
        selector.register(process.stdout, selectors.EVENT_READ)
        deadline = time.monotonic() + timeout
        try:
            while selector.get_map():
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError('probe timed out')
                for key, _ in selector.select(remaining):
                    chunk = os.read(key.fileobj.fileno(), 8192)
                    if not chunk:
                        selector.unregister(key.fileobj)
                        key.fileobj.close()
                        continue
                    if len(output) + len(chunk) > maximum:
                        raise ValueError('probe output exceeded its limit')
                    output.extend(chunk)
        finally:
            selector.close()
        return process.wait(timeout=max(0.1, deadline - time.monotonic())), bytes(output)
    except Exception:
        if process is not None and process.poll() is None:
            process.kill()
            process.wait(timeout=1)
        return None, b''
    finally:
        if process is not None and process.stdout is not None:
            process.stdout.close()


def run(cmd):
    commands = {
        "hostname -I | awk '{print $1}'": ['hostname', '-I'],
        'cat /etc/machine-id': ['cat', '/etc/machine-id'],
    }
    args = commands.get(cmd)
    if args is None:
        return ''
    try:
        returncode, raw = _run_bounded_probe(args)
        if returncode != 0:
            return ''
        output = _bound_local_probe_output(raw.decode('utf-8', errors='replace'))
        return output.strip().split()[0] if output.strip() else ''
    except Exception:
        return ''


def read_mem():
    values = {}
    try:
        for line in _read_bounded_local_text('/proc/meminfo').splitlines():
            k, v = line.split(':', 1)
            values[k] = int(v.strip().split()[0]) * 1024
    except Exception:
        pass
    total = values.get('MemTotal')
    available = values.get('MemAvailable')
    used = total - available if total and available else None
    return used, total


def read_disk(path='/'):
    try:
        st = os.statvfs(path)
        total = st.f_blocks * st.f_frsize
        avail = st.f_bavail * st.f_frsize
        return total - avail, total
    except Exception:
        return None, None


def read_uptime():
    try:
        return int(float(_read_bounded_local_text('/proc/uptime', 256).split()[0]))
    except Exception:
        return None


def read_cpu_usage(interval=0.25):
    def sample():
        fields = [int(x) for x in _read_bounded_local_text('/proc/stat').splitlines()[0].split()[1:]]
        idle = fields[3] + fields[4]
        total = sum(fields)
        return idle, total
    try:
        idle1, total1 = sample()
        time.sleep(interval)
        idle2, total2 = sample()
        total_delta = total2 - total1
        idle_delta = idle2 - idle1
        if total_delta <= 0:
            return None
        return round((1 - idle_delta / total_delta) * 100, 2)
    except Exception:
        return None


def read_cpu_temp():
    candidates = []
    try:
        for path in Path('/sys/class/thermal').glob('thermal_zone*/temp'):
            type_path = path.parent / 'type'
            typ = _read_bounded_local_text(str(type_path), 256).strip().lower() if type_path.exists() else ''
            score = 0 if any(key in typ for key in ('cpu', 'x86_pkg_temp', 'k10temp', 'tctl', 'soc')) else 1
            candidates.append((score, path))
    except Exception:
        pass
    try:
        for path in Path('/sys/class/hwmon').glob('hwmon*/temp*_input'):
            label_path = path.with_name(path.name.replace('_input', '_label'))
            label = _read_bounded_local_text(str(label_path), 256).strip().lower() if label_path.exists() else ''
            score = 0 if any(key in label for key in ('cpu', 'tctl', 'tdie', 'package', 'soc')) else 2
            candidates.append((score, path))
    except Exception:
        pass
    for _, path in sorted(candidates, key=lambda item: item[0]):
        try:
            raw = int(_read_bounded_local_text(str(path), 128).strip())
            celsius = raw / 1000.0 if raw > 1000 else float(raw)
            if -20.0 < celsius < 130.0:
                return round(celsius, 1)
        except Exception:
            continue
    return None


def local_ip():
    ip = run("hostname -I | awk '{print $1}'")
    if ip:
        return ip
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.connect(('8.8.8.8', 80))
        ip = s.getsockname()[0]
        s.close()
        return ip
    except Exception:
        return '127.0.0.1'


def payload(args):
    mem_used, mem_total = read_mem()
    disk_used, disk_total = read_disk('/')
    hostname = socket.gethostname()
    client_id = args.client_id or run('cat /etc/machine-id') or hostname
    result, result_path = read_command_result(args.cache_dir)
    last_command_result = None
    last_command_at = None
    if result:
        last_command_result = result
        last_command_at = result.get('finished_at') or result.get('started_at')
    displays = detect_displays(max_displays=getattr(args, 'max_displays', 4))
    active_layout_id = args.active_layout_id
    active_layout_revision = None
    try:
        cached_cfg = Path(args.cache_dir, 'client-config.json')
        if cached_cfg.exists():
            cached = _read_json_file(cached_cfg, {})
            active_layout_id = active_layout_id or cached.get('assigned_layout_id')
            value = cached.get('active_layout_revision')
            active_layout_revision = int(value) if value is not None else None
    except Exception:
        pass
    for display in displays:
        try:
            display_index = int(display.get('display_index', 0))
            display_cfg_path = Path(args.cache_dir, 'client-config.json' if display_index == 0 else f'display-config-{display_index}.json')
            display_cfg = _read_json_file(display_cfg_path, {})
            display['active_layout_id'] = display_cfg.get('assigned_layout_id') or active_layout_id
            value = display_cfg.get('active_layout_revision')
            display['active_layout_revision'] = int(value) if value is not None else active_layout_revision
        except Exception:
            display['active_layout_id'] = active_layout_id
            display['active_layout_revision'] = active_layout_revision
    return {
        'client_agent': True,
        'client_installed': True,
        'identity_source': 'persistent_client_id',
        'client_id': client_id,
        'pairing_code': client_pairing_code(client_id),
        'hostname': args.name or hostname,
        'address': local_ip(),
        'role': args.role,
        'version': args.version,
        'uptime_seconds': read_uptime(),
        'cpu_usage': read_cpu_usage(),
        'cpu_temp': read_cpu_temp(),
        'memory_used': mem_used,
        'memory_total': mem_total,
        'disk_used': disk_used,
        'disk_total': disk_total,
        'active_layout_id': active_layout_id,
        'active_layout_revision': active_layout_revision,
        'last_command_result': last_command_result,
        'last_command_at': last_command_at,
        'displays': displays,
        # Display count governance (Phase 1A, 2026-08-02). Read from
        # config.json which the installer writes after DRM detection, and the
        # admin /admin/display page can update. Heartbeat is the carrier;
        # the server stores both fields verbatim.
        'installer_detected_max_displays': _display_governance_count('installer'),
        'max_displays': _display_governance_count('override'),
        'touch_binding': _touch_binding(),
        'theme': _read_theme(),
    }




def tls_context():
    """Use the Screentra Cast CA bundle directly when present, independent of OS trust."""
    cafile = os.environ.get('RIPLEY_CA_CERT') or str(Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt')
    if not cafile or not Path(cafile).is_file():
        raise RuntimeError('Screentra Cast CA certificate is unavailable')
    try:
        return ssl.create_default_context(
            cadata=_read_real_file(Path(cafile), max_bytes=256 * 1024).decode('utf-8')
        )
    except Exception as e:
        raise RuntimeError('Screentra Cast CA certificate is invalid') from e


def validate_server_url(server):
    parsed = urlparse((server or '').strip())
    if parsed.scheme not in ('https', 'http') or not parsed.hostname:
        raise ValueError('server URL must include an https:// origin')
    if parsed.scheme == 'http' and parsed.hostname not in ('127.0.0.1', 'localhost', '::1'):
        raise ValueError('non-loopback server URLs must use HTTPS')
    return parsed

def urlopen_ripley(req, timeout=10):
    kw = {'timeout': timeout}
    parsed = validate_server_url(req.full_url)
    if parsed.scheme == 'https':
        ctx = tls_context()
        kw['context'] = ctx
    return urllib.request.urlopen(req, **kw)


def client_auth_token():
    """Read the per-client token without ever printing or logging it."""
    token = os.environ.get('RIPLEY_CLIENT_AUTH_TOKEN', '').strip()
    if token:
        return token
    path = os.environ.get(
        'RIPLEY_CLIENT_AUTH_TOKEN_FILE',
        str(Path.home() / '.local/share/screentra-client/client-auth-token'),
    )
    try:
        return _read_real_file(Path(path), max_bytes=4096).decode('utf-8').strip()
    except (OSError, UnicodeError, ValueError):
        return ''


def client_auth_headers(token=None):
    token = client_auth_token() if token is None else str(token).strip()
    return {'X-SCREENTRA-CLIENT-TOKEN': token} if token else {}


ADDON_API_VERSION = '1'
MAX_ADDON_PACKAGE_BYTES = 8 * 1024 * 1024
MAX_ADDON_EXTRACTED_BYTES = 8 * 1024 * 1024
MAX_ADDON_MEMBER_BYTES = 4 * 1024 * 1024
MAX_ADDON_MANIFEST_BYTES = 256 * 1024
MAX_ADDON_SIGNATURE_BYTES = 16 * 1024
ADDON_ID_RE = re.compile(r'^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$')
ADDON_VERSION_RE = re.compile(r'^[a-z0-9][a-z0-9._-]{0,63}$')
CLIENT_CAPABILITIES = frozenset({
    'render_only',
    'camera_capture',
    'microphone_capture',
    'local_inference',
    'client_service',
})
CLIENT_SERVICE_FIELDS = frozenset({
    'id',
    'image',
    'image_digest',
    'socket_name',
    'cpu_millis',
    'memory_bytes',
    'pids',
    'writable_bytes',
    'model_id',
    'model_sha256',
})
GENERIC_ADDON_ERROR = 'signed addon cache update failed'
GENERIC_INVENTORY_ERROR = 'addon inventory unavailable'


def _absolute_path(path):
    return Path(os.path.abspath(os.fspath(path)))


def _ensure_real_directory(path, create=False):
    """Validate or create a directory without following symlinked ancestors."""
    current = Path(_absolute_path(path).anchor)
    parts = _absolute_path(path).parts[1:]
    for part in parts:
        current /= part
        try:
            metadata = os.lstat(current)
        except FileNotFoundError:
            if not create:
                return False
            current.mkdir()
            metadata = os.lstat(current)
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
            raise ValueError('addon cache directory is not a real directory')
    return True


def _path_exists(path):
    try:
        os.lstat(path)
        return True
    except FileNotFoundError:
        return False


def _reject_symlinked_ancestors(path):
    current = Path(_absolute_path(path).anchor)
    for part in _absolute_path(path).parts[1:]:
        current /= part
        try:
            metadata = os.lstat(current)
        except FileNotFoundError:
            break
        if stat.S_ISLNK(metadata.st_mode):
            raise ValueError('addon cache path contains a symlink')


def _require_real_file(path):
    """Reject symlinks and non-regular files before cache reads."""
    _reject_symlinked_ancestors(path)
    metadata = os.lstat(path)
    if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
        raise ValueError('addon cache file is not a regular file')
    return metadata


def _read_real_file(path, max_bytes=MAX_JSON_FILE_BYTES):
    _require_real_file(path)
    flags = os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0)
    descriptor = os.open(os.fspath(path), flags)
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > max_bytes:
            raise ValueError('addon cache file exceeds its bound')
        return os.read(descriptor, max_bytes + 1)
    finally:
        os.close(descriptor)


def _read_cache_json(path, default):
    if not _path_exists(path):
        return default
    try:
        return _parse_server_json(_read_real_file(path).decode('utf-8'))
    except (OSError, UnicodeError, ValueError, json.JSONDecodeError):
        raise ValueError('addon cache metadata is invalid')


def _validate_addon_version(version):
    if not isinstance(version, str) or not ADDON_VERSION_RE.fullmatch(version):
        raise ValueError('addon inventory contains an unsafe version')
    return version


def _validate_client_service_token(value, field):
    if not isinstance(value, str) or not 0 < len(value) <= 64 or not re.fullmatch(r'[a-z0-9._-]+', value):
        raise ValueError(f'invalid client service {field}')


def _validate_client_service_image(value):
    if (
        not isinstance(value, str)
        or not value
        or len(value) > 255
        or '..' in value
        or '://' in value
        or ':' in value
        or '@' in value
        or '//' in value
        or value.startswith('/')
        or value.endswith('/')
        or any(not (character.isascii() and (character.isalnum() or character in '._-/')) for character in value)
        or any(
            not component
            or component in ('.', '..')
            or not component[0].isascii()
            or not component[0].isalnum()
            or not component[-1].isascii()
            or not component[-1].isalnum()
            for component in value.split('/')
        )
    ):
        raise ValueError('invalid client service image reference')


def _validate_client_service_model_identity(service):
    model_id = service.get('model_id')
    model_sha256 = service.get('model_sha256')
    if (model_id is None) != (model_sha256 is None):
        raise ValueError('client service model_id and model_sha256 must be declared together')
    if model_id is not None:
        _validate_client_service_token(model_id, 'model id')
        if not isinstance(model_sha256, str) or not re.fullmatch(r'[0-9a-f]{64}', model_sha256):
            raise ValueError('client service model_sha256 must be a lowercase hexadecimal digest')


def _validate_client_extension_capabilities(manifest):
    capabilities = manifest.get('client_capabilities', [])
    if not isinstance(capabilities, list):
        raise ValueError('client_capabilities must be a list')
    seen = set()
    for capability in capabilities:
        if not isinstance(capability, str) or capability not in CLIENT_CAPABILITIES:
            raise ValueError('unsupported client capability')
        if capability in seen:
            raise ValueError('duplicate client capability')
        seen.add(capability)
    if 'local_inference' in seen and 'microphone_capture' not in seen:
        raise ValueError('local_inference requires microphone_capture')
    if 'local_inference' in seen and 'client_service' not in seen:
        raise ValueError('local_inference requires client_service')
    requests_service = 'client_service' in seen
    service = manifest.get('client_service')
    if requests_service != (service is not None):
        raise ValueError('client_service capability and metadata must be declared together')
    if service is None:
        return
    if not isinstance(service, dict) or set(service) - CLIENT_SERVICE_FIELDS:
        raise ValueError('client service metadata contains unsupported fields')
    required = {
        'id', 'image', 'image_digest', 'socket_name',
        'cpu_millis', 'memory_bytes', 'pids', 'writable_bytes',
    }
    if not required.issubset(service):
        raise ValueError('client service metadata is incomplete')
    _validate_client_service_token(service['id'], 'id')
    _validate_client_service_token(service['socket_name'], 'socket name')
    _validate_client_service_image(service['image'])
    if not isinstance(service['image_digest'], str) or not re.fullmatch(
            r'sha256:[0-9a-f]{64}', service['image_digest']):
        raise ValueError('invalid client service image digest')
    for field, minimum, maximum in (
        ('cpu_millis', 1, 4000),
        ('memory_bytes', 64 * 1024 * 1024, 2 * 1024 * 1024 * 1024),
        ('pids', 1, 256),
    ):
        value = service[field]
        if isinstance(value, bool) or not isinstance(value, int) or not minimum <= value <= maximum:
            raise ValueError(f'client service {field} is outside the bounded range')
    writable_bytes = service['writable_bytes']
    if isinstance(writable_bytes, bool) or not isinstance(writable_bytes, int) or not 0 <= writable_bytes <= 512 * 1024 * 1024:
        raise ValueError('client service writable_bytes is outside the bounded range')
    if 'local_inference' in seen and service.get('model_id') is None:
        raise ValueError('local_inference requires an explicit model identity and digest')
    _validate_client_service_model_identity(service)


def _validate_addon_manifest_metadata(manifest, expected):
    """Validate signed addon metadata against the server inventory contract."""
    if not isinstance(manifest, dict) or manifest.get('schema_version') != 1:
        raise ValueError('unsupported addon manifest schema')
    if manifest.get('kind') != 'client_extension' or manifest.get('client_api_version') != ADDON_API_VERSION:
        raise ValueError('unsupported client addon API version or kind')
    addon_id = manifest.get('id')
    if not isinstance(addon_id, str) or not ADDON_ID_RE.fullmatch(addon_id):
        raise ValueError('invalid addon id')
    if addon_id != expected.get('id') or manifest.get('version') != expected.get('version'):
        raise ValueError('addon package does not match the server inventory')
    if manifest.get('server_entrypoint') is not None:
        raise ValueError('client addon contains a server entrypoint')
    entrypoint = manifest.get('client_entrypoint')
    digest = manifest.get('client_sha256')
    if not isinstance(entrypoint, str) or not entrypoint.startswith('client/'):
        raise ValueError('invalid addon entrypoint')
    if not isinstance(digest, str) or not re.fullmatch(r'[0-9a-fA-F]{64}', digest):
        raise ValueError('invalid addon entrypoint digest')
    if digest.lower() != str(expected.get('client_sha256', '')).lower():
        raise ValueError('addon package digest does not match inventory')
    _validate_client_extension_capabilities(manifest)
    return entrypoint, digest


def _verify_addon_manifest_signature(manifest_path, signature_path):
    """Verify detached manifest bytes with the configured addon public key."""
    _read_real_file(signature_path, MAX_ADDON_SIGNATURE_BYTES)
    public_key = addon_public_key_path()
    try:
        public_key_bytes = _read_real_file(public_key, 64 * 1024)
    except (OSError, ValueError):
        raise ValueError('addon signing public key is unavailable')
    temporary_key = None
    try:
        descriptor, temporary_name = tempfile.mkstemp(prefix='.addon-key-', suffix='.pub')
        temporary_key = Path(temporary_name)
        with os.fdopen(descriptor, 'wb') as handle:
            handle.write(public_key_bytes)
        os.chmod(temporary_key, 0o600)
        result = subprocess.run(
            ['openssl', 'pkeyutl', '-verify', '-rawin', '-pubin', '-inkey', str(temporary_key),
             '-sigfile', str(signature_path), '-in', str(manifest_path)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=10,
            check=False,
        )
    finally:
        if temporary_key is not None:
            try:
                temporary_key.unlink()
            except FileNotFoundError:
                pass
    if result.returncode != 0:
        raise ValueError('addon manifest signature verification failed')


def _verify_cached_addon(target, active, expected):
    """Revalidate persisted addon files before accepting verified_cached."""
    if set(active) != {'id', 'version', 'client_sha256', 'entrypoint'}:
        raise ValueError('addon cache metadata is invalid')
    manifest_path = target / 'manifest.json'
    signature_path = target / 'manifest.sig'
    manifest_bytes = _read_real_file(manifest_path, MAX_ADDON_MANIFEST_BYTES)
    try:
        manifest = _parse_addon_manifest(manifest_bytes)
    except (UnicodeError, ValueError, json.JSONDecodeError):
        raise ValueError('addon cache manifest is invalid')
    entrypoint, digest = _validate_addon_manifest_metadata(manifest, expected)
    if (active['id'] != expected['id'] or active['version'] != expected['version'] or
            str(active['client_sha256']).lower() != expected['client_sha256'].lower() or
            active['entrypoint'] != entrypoint):
        raise ValueError('addon cache metadata does not match the signed manifest')
    client_path = target / entrypoint
    client_bytes = _read_real_file(client_path, MAX_ADDON_MEMBER_BYTES)
    if hashlib.sha256(client_bytes).hexdigest().lower() != digest.lower():
        raise ValueError('addon entrypoint SHA-256 verification failed')
    _verify_addon_manifest_signature(manifest_path, signature_path)
    return entrypoint


def _atomic_exchange(left, right):
    """Atomically exchange two same-filesystem paths on Linux."""
    if sys.platform != 'linux':
        raise OSError('atomic directory exchange is unavailable')
    libc = ctypes.CDLL(None, use_errno=True)
    renameat2 = getattr(libc, 'renameat2', None)
    if renameat2 is None:
        raise OSError('atomic directory exchange is unavailable')
    renameat2.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    renameat2.restype = ctypes.c_int
    result = renameat2(-100, os.fsencode(left), -100, os.fsencode(right), 0x2)
    if result != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))


def addon_public_key_path():
    return Path(os.environ.get(
        'SCREENTRA_CAST_ADDON_SIGNING_PUBLIC_KEY',
        '/etc/screentra-cast/addon-signing.pub',
    ))


def _safe_addon_member(name):
    normalized = posixpath.normpath(name)
    if normalized in ('.', '') or normalized.startswith('/') or normalized.startswith('../') or '/../' in normalized:
        raise ValueError('addon package contains an unsafe path')
    if normalized not in ('manifest.json', 'manifest.sig') and not normalized.startswith('client/'):
        raise ValueError('addon package contains an unexpected member')
    return normalized


def _parse_addon_manifest(manifest_bytes):
    def reject_duplicate_fields(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError('addon manifest contains duplicate JSON fields')
            result[key] = value
        return result

    try:
        value = json.loads(
            manifest_bytes.decode('utf-8'),
            object_pairs_hook=reject_duplicate_fields,
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError()),
        )
    except (UnicodeDecodeError, json.JSONDecodeError, ValueError) as exc:
        raise ValueError('addon manifest is not valid JSON') from exc
    if not isinstance(value, dict):
        raise ValueError('addon manifest must be an object')
    return value


def _extract_verified_addon_package(package_bytes, expected, staging_parent=None):
    if len(package_bytes) > MAX_ADDON_PACKAGE_BYTES:
        raise ValueError('addon package exceeds the client limit')
    staging = Path(tempfile.mkdtemp(
        prefix='.addon-verify-',
        dir=os.fspath(staging_parent) if staging_parent is not None else None,
    ))
    try:
        with tarfile.open(fileobj=io.BytesIO(package_bytes), mode='r:gz') as archive:
            seen = set()
            extracted_bytes = 0
            for index, member in enumerate(archive):
                if index >= 64:
                    raise ValueError('addon package contains too many members')
                name = _safe_addon_member(member.name)
                if name in seen:
                    raise ValueError('addon package contains duplicate members')
                seen.add(name)
                if member.isdir():
                    continue
                if not member.isfile() or member.size > MAX_ADDON_MEMBER_BYTES:
                    raise ValueError('addon package contains an unsupported or oversized file')
                source = archive.extractfile(member)
                if source is None:
                    raise ValueError('addon package member cannot be read')
                target = staging / name
                target.parent.mkdir(parents=True, exist_ok=True)
                member_bytes = source.read(member.size + 1)
                if len(member_bytes) != member.size:
                    raise ValueError('addon package member size changed while reading')
                extracted_bytes += len(member_bytes)
                if extracted_bytes > MAX_ADDON_EXTRACTED_BYTES:
                    raise ValueError('addon package extracted data exceeds the client limit')
                target.write_bytes(member_bytes)
        manifest_path = staging / 'manifest.json'
        signature_path = staging / 'manifest.sig'
        try:
            manifest_bytes = _read_real_file(manifest_path, MAX_ADDON_MANIFEST_BYTES)
            _read_real_file(signature_path, MAX_ADDON_SIGNATURE_BYTES)
        except (OSError, ValueError) as exc:
            raise ValueError('addon package is missing or redirects its metadata') from exc
        manifest = _parse_addon_manifest(manifest_bytes)
        entrypoint, digest = _validate_addon_manifest_metadata(manifest, expected)
        client_path = staging / entrypoint
        try:
            client_bytes = _read_real_file(client_path, MAX_ADDON_MEMBER_BYTES)
        except (OSError, ValueError) as exc:
            raise ValueError('addon entrypoint is missing or redirects its content') from exc
        if hashlib.sha256(client_bytes).hexdigest().lower() != digest.lower():
            raise ValueError('addon entrypoint SHA-256 verification failed')
        _verify_addon_manifest_signature(manifest_path, signature_path)
        return staging, manifest, entrypoint
    except Exception:
        shutil.rmtree(staging, ignore_errors=True)
        raise


def _publish_verified_addon(target, staging, active_path, active_text):
    """Publish a verified directory with rollback-safe active metadata."""
    _ensure_real_directory(target.parent)
    _ensure_real_directory(staging)
    target_exists = _path_exists(target)
    if target_exists:
        _ensure_real_directory(target)
    old_active = _read_real_file(active_path) if _path_exists(active_path) else None
    try:
        if target_exists:
            _atomic_exchange(staging, target)
        else:
            os.replace(staging, target)
        _atomic_write_text(active_path, active_text)
    except Exception:
        try:
            if target_exists:
                _atomic_exchange(staging, target)
            elif _path_exists(target):
                _ensure_real_directory(target)
                shutil.rmtree(target)
            if old_active is None:
                if _path_exists(active_path):
                    _require_real_file(active_path)
                    Path(active_path).unlink()
            else:
                _atomic_write_text(active_path, old_active.decode('utf-8'))
        finally:
            if _path_exists(staging):
                _ensure_real_directory(staging)
                shutil.rmtree(staging)
        raise
    if _path_exists(staging):
        _ensure_real_directory(staging)
        shutil.rmtree(staging)


def fetch_addon_bytes(server, client_id, addon_id):
    url = (server.rstrip('/') + '/api/clients/' + quote(client_id, safe='') +
           '/addons/' + quote(addon_id, safe='') + '/package')
    req = urllib.request.Request(url, headers=client_auth_headers())
    with urlopen_ripley(req, timeout=20) as response:
        package = response.read(MAX_ADDON_PACKAGE_BYTES + 1)
    if len(package) > MAX_ADDON_PACKAGE_BYTES:
        raise ValueError('addon package exceeds the client limit')
    return package


def client_capability_status():
    """Report local capability observations without enabling any service."""
    camera_nodes = sorted(Path('/dev').glob('video*'))
    microphone_nodes = sorted(Path('/dev/snd').glob('pcm*C*D*c')) if Path('/dev/snd').is_dir() else []
    return [
        {
            'id': 'render_only',
            'state': 'available',
            'detail': 'Built-in declarative renderer is available',
        },
        {
            'id': 'camera_capture',
            'state': 'available' if camera_nodes else 'unavailable',
            'detail': ('Detected local video device' if camera_nodes
                       else 'No local video capture device detected'),
        },
        {
            'id': 'microphone_capture',
            'state': 'available' if microphone_nodes else 'unavailable',
            'detail': ('Detected local ALSA capture device' if microphone_nodes
                       else 'No local ALSA capture device detected'),
        },
        {
            'id': 'local_inference',
            'state': 'disabled',
            'detail': 'Signed client inference service is not enabled',
        },
        {
            'id': 'client_service',
            'state': 'disabled',
            'detail': 'Trusted client service runtime is not enabled',
        },
    ]


def sync_client_addons(server, client_id, cache_dir):
    """Fetch and verify enabled addon packages without executing their code."""
    status_path = Path(cache_dir) / 'addon-status.json'
    status = {
        'at': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()),
        'addons': [],
        'capabilities': client_capability_status(),
        # No trusted client supervisor is enabled yet. Keep this explicit so a
        # missing service report cannot be mistaken for a running service.
        'services': [],
    }
    try:
        url = server.rstrip('/') + '/api/clients/' + quote(client_id, safe='') + '/addons'
        req = urllib.request.Request(url, headers=client_auth_headers())
        with urlopen_ripley(req, timeout=10) as response:
            inventory = _parse_server_json(
                _read_bounded_response(response, MAX_JSON_FILE_BYTES)
            )
        addons = inventory.get('addons') if isinstance(inventory, dict) else None
        if not isinstance(addons, list):
            raise ValueError('server returned an invalid addon inventory')
    except Exception:
        status['error'] = GENERIC_INVENTORY_ERROR
        _write_status_report(status_path, status)
        return status

    validated = []
    try:
        for expected in addons:
            if not isinstance(expected, dict) or not ADDON_ID_RE.fullmatch(str(expected.get('id', ''))):
                raise ValueError('invalid addon inventory entry')
            version = _validate_addon_version(expected.get('version'))
            if expected.get('client_api_version') != ADDON_API_VERSION:
                raise ValueError('unsupported addon API version')
            if not isinstance(expected.get('client_sha256'), str) or not re.fullmatch(
                    r'[0-9a-fA-F]{64}', expected['client_sha256']):
                raise ValueError('invalid addon inventory digest')
            validated.append((expected, version))
    except Exception:
        for expected in addons:
            item_status = {}
            if isinstance(expected, dict) and ADDON_ID_RE.fullmatch(str(expected.get('id', ''))):
                item_status['id'] = expected['id']
            item_status.update({'state': 'failed', 'error': GENERIC_ADDON_ERROR})
            status['addons'].append(item_status)
        status['error'] = GENERIC_INVENTORY_ERROR
        _write_status_report(status_path, status)
        return status

    addon_root = Path(os.environ.get('RIPLEY_CLIENT_ADDONS_DIR', str(Path(cache_dir).parent / 'addons')))
    desired_ids = {expected['id'] for expected, _ in validated}
    try:
        _ensure_real_directory(addon_root, create=True)
    except Exception:
        for expected, version in validated:
            status['addons'].append({
                'id': expected['id'], 'version': version,
                'state': 'failed', 'error': GENERIC_ADDON_ERROR,
            })
        status['error'] = GENERIC_ADDON_ERROR
        _write_status_report(status_path, status)
        return status

    for expected, version in validated:
        item_status = {'id': expected['id'], 'version': version}
        try:
            id_dir = addon_root / expected['id']
            if _path_exists(id_dir):
                _ensure_real_directory(id_dir)
            target = id_dir / version
            if _path_exists(target):
                _ensure_real_directory(target)
            active_path = id_dir / 'active.json'
            active = _read_cache_json(active_path, {}) if _path_exists(id_dir) else {}
            target_exists = _path_exists(target)
            if target_exists:
                if (not isinstance(active, dict) or active.get('id') != expected['id'] or
                        active.get('version') != version or
                        str(active.get('client_sha256', '')).lower() != expected['client_sha256'].lower()):
                    item_status.update({'state': 'failed', 'error': GENERIC_ADDON_ERROR})
                    status['addons'].append(item_status)
                    continue
            cached_entrypoint = active.get('entrypoint')
            if cached_entrypoint is not None:
                if not isinstance(cached_entrypoint, str) or not cached_entrypoint.startswith('client/'):
                    raise ValueError('addon cache entrypoint is unsafe')
                if _safe_addon_member(cached_entrypoint) != cached_entrypoint:
                    raise ValueError('addon cache entrypoint is unsafe')
            cached_file = target / cached_entrypoint if cached_entrypoint and _path_exists(target) else None
            if (active.get('id') == expected['id'] and active.get('version') == version and
                    str(active.get('client_sha256', '')).lower() == expected['client_sha256'].lower() and
                    cached_file is not None):
                try:
                    _verify_cached_addon(target, active, expected)
                except Exception:
                    item_status.update({'state': 'failed', 'error': GENERIC_ADDON_ERROR})
                    status['addons'].append(item_status)
                    continue
                item_status.update({'state': 'verified_cached', 'entrypoint': cached_entrypoint})
                status['addons'].append(item_status)
                continue

            package = fetch_addon_bytes(server, client_id, expected['id'])
            staging, manifest, entrypoint = _extract_verified_addon_package(
                package, expected, staging_parent=addon_root)
            if manifest['version'] != version:
                raise ValueError('addon package version changed during verification')
            _validate_client_extension_capabilities(manifest)
            _ensure_real_directory(id_dir, create=True)
            if _path_exists(target):
                _ensure_real_directory(target)
            _publish_verified_addon(
                target,
                staging,
                active_path,
                json.dumps({
                    'id': manifest['id'], 'version': manifest['version'],
                    'client_sha256': manifest['client_sha256'],
                    'entrypoint': entrypoint,
                }, indent=2),
            )
            item_status.update({'state': 'verified', 'entrypoint': entrypoint})
        except Exception:
            item_status.update({'state': 'failed', 'error': GENERIC_ADDON_ERROR})
        status['addons'].append(item_status)

    if len(desired_ids) == len(validated):
        for child in addon_root.iterdir():
            if child.is_symlink() or not child.is_dir() or not ADDON_ID_RE.fullmatch(child.name) or child.name in desired_ids:
                continue
            active_path = child / 'active.json'
            if not _path_exists(active_path):
                continue
            try:
                _ensure_real_directory(child)
                _require_real_file(active_path)
                shutil.rmtree(child)
            except Exception:
                continue
    _write_status_report(status_path, status)
    return status


FONT_SYNC_MAX_FONTS = 200
FONT_SYNC_MAX_BYTES = 8 * 1024 * 1024
FONT_FILENAME_RE = re.compile(r'^[A-Za-z0-9_-]{1,96}-[0-9]{3}\.woff2$')
FONT_FAMILY_RE = re.compile(r'^[A-Za-z0-9 _-]{1,96}$')


def sync_installed_fonts(server, cache_dir):
    """Offline-first (0.1.13): mirror the server's installed Google Fonts into the client cache.

    Lists /api/fonts/installed, downloads new or changed woff2 files (verified against the server's SHA-256),
    removes fonts the server no longer has, and writes fonts/manifest.json for the cached renderer, which
    generates an @font-face rule for every synced font.  On any network error the existing cache is kept.
    """
    fonts_dir = Path(cache_dir) / 'fonts'
    if not _ensure_real_directory(fonts_dir, create=True):
        return {'error': 'fonts cache directory is not a real directory'}
    req = urllib.request.Request(server.rstrip('/') + '/api/fonts/installed', headers=client_auth_headers())
    with urlopen_ripley(req, timeout=10) as response:
        listing = json.loads(_read_bounded_response(response, 512 * 1024))
    if not isinstance(listing, list):
        return {'error': 'unexpected font listing'}
    manifest_path = fonts_dir / 'manifest.json'
    previous = {f.get('filename'): f for f in (_read_cache_json(manifest_path, {}).get('fonts') or []) if isinstance(f, dict)}
    synced, errors = [], []
    for item in listing[:FONT_SYNC_MAX_FONTS]:
        if not isinstance(item, dict):
            continue
        filename = str(item.get('filename') or '')
        family = str(item.get('family') or '')
        sha = str(item.get('sha256') or '').lower()
        try:
            weight = int(item.get('weight') or 400)
        except (TypeError, ValueError):
            continue
        if not FONT_FILENAME_RE.match(filename) or not FONT_FAMILY_RE.match(family) or not (100 <= weight <= 900):
            continue
        if not re.fullmatch(r'[0-9a-f]{64}', sha):
            continue  # older servers do not publish a digest; nothing to verify against
        target = fonts_dir / filename
        have = previous.get(filename)
        if have and have.get('sha256') == sha and target.is_file() and not target.is_symlink():
            synced.append(have)
            continue
        try:
            freq = urllib.request.Request(server.rstrip('/') + '/uploads/fonts/' + quote(filename), headers=client_auth_headers())
            with urlopen_ripley(freq, timeout=20) as response:
                data = response.read(FONT_SYNC_MAX_BYTES + 1)
            if not isinstance(data, (bytes, bytearray)) or len(data) > FONT_SYNC_MAX_BYTES:
                raise ValueError('font exceeds its size bound')
            if hashlib.sha256(data).hexdigest() != sha:
                raise ValueError('sha256 mismatch')
            tmp = fonts_dir / (filename + '.tmp')
            with open(tmp, 'wb') as fh:
                fh.write(data)
            os.chmod(tmp, 0o644)
            os.replace(tmp, target)
            synced.append({'family': family, 'weight': weight, 'filename': filename, 'sha256': sha})
        except Exception as error:
            errors.append(f'{filename}: {error}')
            if have and target.is_file():
                synced.append(have)
    keep = {f['filename'] for f in synced}
    for entry in fonts_dir.iterdir():
        if entry.name.endswith('.woff2') and entry.name not in keep and entry.is_file():
            try:
                entry.unlink()
            except OSError:
                pass
    _atomic_write_text_if_changed(manifest_path, json.dumps({'fonts': synced}, indent=1, sort_keys=True), 0o644)
    return {'fonts': len(synced), 'errors': errors[:5]}


KIOSK_CONTROL_DIR = Path('/run/screentra-cast/control')


def request_kiosk_restart(index=0):
    """Restart screentra-cast-kiosk@<index>: a request file for the root path unit (works under
    NoNewPrivileges), falling back to the narrowly scoped sudo rule on older installs."""
    index = int(index)
    if not 0 <= index <= 7:
        raise ValueError('display index out of range')
    try:
        if KIOSK_CONTROL_DIR.is_dir() and not KIOSK_CONTROL_DIR.is_symlink():
            (KIOSK_CONTROL_DIR / f'restart-kiosk@{index}').write_text('1')
            return
    except OSError:
        pass
    subprocess.run(['sudo', '-n', 'systemctl', 'restart', f'screentra-cast-kiosk@{index}.service'], check=True, timeout=15)


def post_addon_status(server, client_id, status):
    validate_status_report(status)
    url = server.rstrip('/') + '/api/clients/' + quote(client_id, safe='') + '/addons/status'
    request = urllib.request.Request(
        url,
        data=json.dumps(status).encode('utf-8'),
        headers={'Content-Type': 'application/json', **client_auth_headers()},
        method='POST',
    )
    try:
        with urlopen_ripley(request, timeout=10) as response:
            return response.status == 200
    except urllib.error.HTTPError as error:
        if error.code in (401, 404, 429):
            return False
        raise


def _reject_duplicate_json_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('server JSON contains duplicate fields')
        result[key] = value
    return result


def _parse_server_json(text):
    try:
        return json.loads(
            text,
            object_pairs_hook=_reject_duplicate_json_keys,
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError()),
        )
    except (TypeError, ValueError, UnicodeError) as exc:
        raise ValueError('server response is not valid JSON') from exc


def _parse_command_response(text):
    if not isinstance(text, str) or len(text.encode('utf-8')) > MAX_COMMAND_RESPONSE_BYTES:
        raise ValueError('server command response exceeds its bound')
    result = _parse_server_json(text)
    if result is not None and not isinstance(result, dict):
        raise ValueError('server command response must be an object or null')
    return result


def poll_command(server, client_id, client_token):
    url = server.rstrip('/') + '/api/clients/' + quote(client_id, safe='') + '/command'
    try:
        req = urllib.request.Request(url, headers=client_auth_headers(client_token))
        with urlopen_ripley(req, timeout=5) as r:
            data = _read_bounded_response(r, MAX_COMMAND_RESPONSE_BYTES)
            return _parse_command_response(data)
    except urllib.error.HTTPError as e:
        if e.code in (401, 404, 429):
            return None
        raise
    except Exception:
        return None


def ack_command(server, client_id):
    url = server.rstrip('/') + '/api/clients/' + quote(client_id, safe='') + '/command/ack'
    try:
        req = urllib.request.Request(url, headers=client_auth_headers(), method='POST')
        with urlopen_ripley(req, timeout=5) as r:
            return _read_bounded_response(r, MAX_TEXT_RESPONSE_BYTES)
    except Exception as e:
        print(f'ack failed: {e}', flush=True)
        return None


def write_pending_command(command, cache_dir):
    pending_path = Path(cache_dir) / 'pending-command.json'
    _ensure_real_directory(pending_path.parent, create=True)
    _atomic_write_text(pending_path, json.dumps(command, indent=2))
    print(f'pending command written: {command.get("action")}', flush=True)
    try:
        import subprocess, shutil
        if shutil.which('systemctl'):
            subprocess.run(['systemctl', '--user', 'start', 'screentra-client-actor.service'], timeout=10)
    except Exception as e:
        print(f'actor start skipped/failed: {e}', flush=True)




def read_command_result(cache_dir):
    result_path = Path(cache_dir) / 'command-result.json'
    if not result_path.exists():
        return None, None
    try:
        return _read_json_file(result_path, None), result_path
    except Exception as e:
        print(f'bad command-result.json: {e}', flush=True)
        try: result_path.unlink()
        except Exception: pass
        return None, None


def _preserve_cached_layout_on_empty_config(cache_dir, config_path, data):
    """Keep the last good assignment when the server reports no layout."""
    marker_path = Path(cache_dir) / 'unassigned-layout-confirmation.json'
    if data.get('layout') is not None:
        try:
            marker_path.unlink()
        except FileNotFoundError:
            pass
        return False
    previous = _read_cache_json(config_path, {})
    previous_layout_id = previous.get('assigned_layout_id') if isinstance(previous, dict) else None
    if not previous_layout_id:
        return False
    # If the server still reports an assignment but cannot return its layout,
    # never replace a usable cached layout with the no-layout screen.
    if data.get('assigned_layout_id') is not None:
        return True
    if PRESERVE_CACHED_LAYOUT_ON_UNASSIGNED:
        return True
    now = time.time()
    marker = _read_cache_json(marker_path, {})
    try:
        first_seen = float(marker.get('first_seen', 0))
    except (TypeError, ValueError):
        first_seen = 0
    if marker.get('layout_id') != previous_layout_id or first_seen <= 0:
        _atomic_write_text(marker_path, json.dumps({'layout_id': previous_layout_id, 'first_seen': now}))
        return True
    if now - first_seen < 120:
        return True
    try:
        marker_path.unlink()
    except FileNotFoundError:
        pass
    return False


def fetch_config(server, client_id, cache_dir, display_index=0, config_pattern='assigned-layout-display-{index}.json'):
    url = server.rstrip('/') + '/api/clients/' + quote(client_id, safe='') + '/displays/' + str(display_index) + '/config'
    try:
        req = urllib.request.Request(url, headers=client_auth_headers())
        with urlopen_ripley(req, timeout=10) as r:
            data = _parse_server_json(_read_bounded_response(r, MAX_JSON_FILE_BYTES))
        # Preserve theme (set by heartbeat from local config, sent to server)
        # so it survives across config sync cycles.
        prev_path = Path(cache_dir, 'client-config.json')
        try:
            prev = _read_json_file(prev_path, {})
            if prev.get('theme'):
                data['theme'] = prev['theme']
        except Exception:
            pass
        _ensure_real_directory(Path(cache_dir), create=True)
        config_path = Path(cache_dir, 'client-config.json' if display_index == 0 else f'display-config-{display_index}.json')
        preserve_cached_layout = _preserve_cached_layout_on_empty_config(cache_dir, config_path, data)
        config_text = None if preserve_cached_layout else json.dumps(data, indent=2)
        comparable = dict(data) if isinstance(data, dict) else data
        if isinstance(comparable, dict):
            comparable.pop('server_time', None)
        try:
            previous = _read_cache_json(config_path, {})
            if isinstance(previous, dict):
                previous_comparable = dict(previous)
                previous_comparable.pop('server_time', None)
                if previous_comparable == comparable:
                    config_text = None
        except (OSError, UnicodeError, ValueError, json.JSONDecodeError):
            pass
        if config_text is not None:
            _atomic_write_text_if_changed(config_path, config_text)
        target = config_pattern.format(index=display_index)
        if data.get('layout') is not None:
            # backwards-compat: also write the canonical index=0 name
            _atomic_write_text_if_changed(Path(cache_dir, target), json.dumps(data['layout'], indent=2))
            if display_index == 0:
                _atomic_write_text_if_changed(Path(cache_dir, 'assigned-layout.json'), json.dumps(data['layout'], indent=2))
        elif not preserve_cached_layout:
            for stale in [Path(cache_dir, target), Path(cache_dir, 'assigned-layout.json') if display_index == 0 else None]:
                if stale is None: continue
                try: stale.unlink()
                except FileNotFoundError: pass
        return data
    except Exception as e:
        print(f'config sync failed: {e}', flush=True)
        return None


def fetch_all_displays(server, client_id, cache_dir, display_count, config_pattern, start_index=0):
    """Fetch per-display config and populate cache/assigned-layout-display-N.json."""
    for idx in range(start_index, display_count):
        fetch_config(server, client_id, cache_dir, display_index=idx, config_pattern=config_pattern)


def fetch_admin_users(server, client_id, cache_dir):
    """Sync server users for the local admin login.

    Server users are cached for authenticated local administration; without
    that cache the local admin login remains unprovisioned.
    """
    url = server.rstrip('/') + '/api/clients/' + quote(client_id, safe='') + '/admin-users'
    try:
        req = urllib.request.Request(url, headers=client_auth_headers())
        with urlopen_ripley(req, timeout=10) as r:
            data = _parse_server_json(_read_bounded_response(r, MAX_JSON_FILE_BYTES))
        users = data.get('users') or []
        if users:
            target = Path(cache_dir).parent / 'admin-users.json'
            _ensure_real_directory(target.parent, create=True)
            admin_text = json.dumps(data, indent=2)
            comparable = dict(data)
            comparable.pop('synced_at', None)
            try:
                previous = _read_cache_json(target, {})
                if isinstance(previous, dict):
                    previous_comparable = dict(previous)
                    previous_comparable.pop('synced_at', None)
                    if previous_comparable == comparable:
                        admin_text = None
            except (OSError, UnicodeError, ValueError, json.JSONDecodeError):
                pass
            if admin_text is not None:
                _atomic_write_text_if_changed(target, admin_text)
            print(f'admin users synced: {len(users)}', flush=True)
            return data
        return None
    except Exception as e:
        print(f'admin user sync failed: {e}', flush=True)
        return None

def post(server, data):
    url = server.rstrip('/') + '/api/clients/register'
    payload = dict(data)
    token = client_auth_token()
    if token:
        payload.setdefault('client_auth_token', token)
    req = urllib.request.Request(
        url,
        data=json.dumps(payload).encode(),
        headers={'Content-Type': 'application/json', **client_auth_headers()},
        method='POST',
    )
    with urlopen_ripley(req, timeout=10) as r:
        return r.status, _read_bounded_response(r, MAX_TEXT_RESPONSE_BYTES)


def main():
    def _default_server():
        env_url = os.environ.get('RIPLEY_SERVER_URL')
        if env_url:
            return env_url
        # Fallback: read the persisted server URL the installer writes.
        srv = Path.home() / '.local/share/screentra-client/server'
        if srv.exists():
            try:
                v = _read_real_file(srv, max_bytes=4096).decode('utf-8').strip()
                if v:
                    return v
            except Exception:
                pass
        return None

    ap = argparse.ArgumentParser()
    ap.add_argument('--server', default=_default_server())
    ap.add_argument('--interval', type=int, default=int(os.environ.get('RIPLEY_HEARTBEAT_INTERVAL', '30')))
    ap.add_argument('--once', action='store_true')
    ap.add_argument('--client-id', default=os.environ.get('RIPLEY_CLIENT_ID'))
    ap.add_argument('--name', default=os.environ.get('RIPLEY_CLIENT_NAME'))
    ap.add_argument('--role', default=os.environ.get('RIPLEY_CLIENT_ROLE', 'player'))
    ap.add_argument('--version', default=os.environ.get('RIPLEY_CLIENT_VERSION', '0.1.13-rc.4'))  # release default: 0.1.13-rc.4
    ap.add_argument('--active-layout-id', default=os.environ.get('RIPLEY_ACTIVE_LAYOUT_ID'))
    ap.add_argument('--cache-dir', default=os.environ.get('RIPLEY_CLIENT_CACHE_DIR', os.path.expanduser('~/.local/share/screentra-client/cache')))
    ap.add_argument('--max-displays', type=int, default=int(os.environ.get('RIPLEY_MAX_DISPLAYS', '4')))
    ap.add_argument('--render-base-port', type=int, default=int(os.environ.get('RIPLEY_RENDER_BASE_PORT', '3900')))
    ap.add_argument('--display-config-pattern', default=os.environ.get('RIPLEY_DISPLAY_CONFIG_PATTERN', 'assigned-layout-display-{index}.json'))

    args = ap.parse_args()
    try:
        parsed_server = validate_server_url(args.server)
        if parsed_server.scheme == 'https':
            tls_context()
    except Exception as error:
        ap.error(str(error))

    while True:
        previous_orientation = 'normal'
        try:
            previous_orientation = _read_json_file(Path(args.cache_dir) / 'client-config.json', {}).get('orientation', 'normal')
        except Exception:
            pass
        data = payload(args)
        try:
            status, body = post(args.server, data)
            try:
                response = _parse_server_json(body)
                server_theme = response.get('theme')
                if server_theme in ('midnight', 'light', 'classic'):
                    theme_path = Path(args.cache_dir) / 'client-config.json'
                    try:
                        cached = _read_json_file(theme_path, {})
                    except Exception:
                        cached = {}
                    cached['theme'] = server_theme
                    _ensure_real_directory(theme_path.parent, create=True)
                    _atomic_write_text_if_changed(theme_path, json.dumps(cached, indent=2))
            except Exception:
                pass
        except Exception as e:
            # A temporary server outage must not kill the heartbeat service.
            status, body = 0, ''
            print(f'heartbeat post failed: {e}', flush=True)
        if status == 200 and data.get('last_command_result') is not None:
            rp = Path(args.cache_dir) / 'command-result.json'
            try:
                rp.unlink()
                print('command-result.json uploaded and cleared', flush=True)
            except Exception:
                pass
        # Track previous layout assignment to detect changes.
        prev_layout_path = Path(args.cache_dir) / 'previous-layout-id.txt'
        try:
            previous_layout_id = _read_real_file(prev_layout_path, 4096).decode('utf-8').strip() or None
        except Exception:
            cached_previous = _read_json_file(Path(args.cache_dir) / 'client-config.json', {})
            previous_layout_id = cached_previous.get('assigned_layout_id') or None
        cfg = fetch_config(args.server, data['client_id'], args.cache_dir, display_index=0, config_pattern=args.display_config_pattern)
        if cfg is None:
            # A transient 429/network failure must not turn a valid cached
            # assignment into "No layout assigned" on the renderer.
            cached_cfg = _read_json_file(Path(args.cache_dir) / 'client-config.json', {})
            current_layout_id = cached_cfg.get('assigned_layout_id') or previous_layout_id
            current_orientation = cached_cfg.get('orientation', previous_orientation)
        else:
            current_layout_id = cfg.get('assigned_layout_id')
            current_orientation = cfg.get('orientation', previous_orientation)
        # Restart kiosk on layout assignment change (e.g. after server nudge or editor assign).
        if cfg and current_layout_id and current_layout_id != previous_layout_id:
            try:
                # Persist the observed assignment before restarting the kiosk.
                # The kiosk restart can restart this heartbeat service too; writing
                # afterward caused the same assignment to trigger repeatedly.
                _atomic_write_text_if_changed(prev_layout_path, current_layout_id)
                request_kiosk_restart(0)
                print(f'layout changed {previous_layout_id} -> {current_layout_id}; kiosk restarted', flush=True)
            except Exception as e:
                print(f'layout-change restart failed: {e}', flush=True)
        elif cfg and current_layout_id:
            _atomic_write_text_if_changed(prev_layout_path, current_layout_id or '')
        if cfg and current_orientation != previous_orientation:
            try:
                request_kiosk_restart(0)
                print(f'orientation changed {previous_orientation} -> {current_orientation}; kiosk restarted', flush=True)
            except Exception as e:
                print(f'orientation restart failed: {e}', flush=True)
        fetch_all_displays(args.server, data['client_id'], args.cache_dir, len(data.get('displays') or []), args.display_config_pattern, start_index=1)
        fetch_admin_users(args.server, data['client_id'], args.cache_dir)
        addon_status = sync_client_addons(args.server, data['client_id'], args.cache_dir)
        try:
            font_status = sync_installed_fonts(args.server, args.cache_dir)
            if font_status.get('errors') or font_status.get('error'):
                print(f'font sync: {json.dumps(font_status, separators=(",", ":"))}', flush=True)
        except Exception as error:
            print(f'font sync skipped (keeping cached fonts): {error}', flush=True)
        try:
            post_addon_status(args.server, data['client_id'], addon_status)
        except Exception as error:
            print(f'addon status report failed: {error}', flush=True)
        if addon_status.get('addons') or addon_status.get('error'):
            print(f'addon sync: {json.dumps(addon_status, separators=(",", ":"))}', flush=True)
        assigned = current_layout_id
        cmd = poll_command(args.server, data['client_id'], client_auth_token())
        if cmd:
            write_pending_command(cmd, args.cache_dir)
            ack = ack_command(args.server, data['client_id'])
            print(f'heartbeat status={status} client_id={data["client_id"]} assigned_layout={assigned} command={cmd.get("action")} ack={ack}', flush=True)
        else:
            print(f'heartbeat status={status} client_id={data["client_id"]} assigned_layout={assigned}', flush=True)

        # Persist a per-display cache so the renderer can show
        # the connector / resolution label on the no-layout page.
        try:
            for d in data.get('displays') or []:
                idx = d.get('display_index')
                if idx is None: continue
                _atomic_write_text_if_changed(
                    Path(args.cache_dir, f'display-{idx}.json'),
                    __import__('json').dumps(d),
                )
        except Exception:
            pass

        # Persist a small status file so the renderer's no-layout page
        # can read live heartbeat info (last_seen, connection, assigned_layout_id)
        try:
            from datetime import datetime as _dt, timezone as _tz
            status_payload = {
                'at': _dt.now(_tz.utc).isoformat(),
                'connection': 'online' if status == 200 else 'offline',
                'assigned_layout_id': assigned,
                'pairing_code': client_pairing_code(data['client_id']),
            }
            _ensure_real_directory(Path(args.cache_dir), create=True)
            _atomic_write_text(
                Path(args.cache_dir) / 'last-heartbeat.json',
                __import__('json').dumps(status_payload),
            )
        except Exception:
            pass
        if args.once:
            print(body)
            return 0
        time.sleep(args.interval)


if __name__ == '__main__':
    raise SystemExit(main())

PY
chmod +x "$HEARTBEAT"
ln -sf "$HEARTBEAT" "$BIN_DIR/screentra-client-heartbeat"

cat > "$INSTALL_DIR/no-layout.html" <<'PY_NOLAYOUT'
<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>Screentra Cast Player display</title>
<style>
  :root {
    --bg: #0b1220;
    --bg2: #0f172a;
    --line: rgba(148,163,184,.18);
    --text: #e2e8f0;
    --muted: #94a3b8;
    --accent: #38bdf8;
    --accent2: #22d3ee;
    --ok: #22c55e;
    --warn: #f59e0b;
    --err: #ef4444;
    --card: rgba(15,23,42,.72);
  }
  * { box-sizing: border-box; }
  html, body {
    cursor: none; margin: 0; padding: 0; height: 100%; }
  body {
    background:
      radial-gradient(1200px 800px at 75% -10%, rgba(56,189,248,.18), transparent 60%),
      radial-gradient(900px 700px at 10% 110%, rgba(34,211,238,.14), transparent 55%),
      linear-gradient(160deg, var(--bg) 0%, var(--bg2) 100%);
    color: var(--text);
    font-family: ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, "Helvetica Neue", Arial, sans-serif;
    overflow: hidden;
  }
  .wrap {
    display: flex;
    align-items: center;
    justify-content: center;
    height: 100%;
    padding: 4vh 4vw;
  }
  .card {
    width: min(1100px, 92vw);
    background: var(--card);
    border: 1px solid var(--line);
    border-radius: 18px;
    padding: clamp(20px, 3vw, 40px);
    backdrop-filter: blur(12px);
    box-shadow: 0 30px 80px rgba(0,0,0,.45);
    position: relative;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 14px;
    margin-bottom: 14px;
  }
  .brand .dot {
    width: 14px; height: 14px;
    border-radius: 50%;
    background: var(--accent);
    box-shadow: 0 0 24px var(--accent);
  }
  .brand .name {
    font-size: clamp(22px, 2.4vw, 32px);
    font-weight: 700;
    letter-spacing: .5px;
  }
  .brand .role {
    margin-left: auto;
    margin-right: 60px;
    color: var(--muted);
    font-size: 12px;
    letter-spacing: .12em;
    text-transform: uppercase;
  }
  .title {
    font-size: clamp(28px, 3.4vw, 48px);
    font-weight: 800;
    margin: 6px 0 4px;
    line-height: 1.1;
    background: linear-gradient(90deg, var(--accent), var(--accent2));
    -webkit-background-clip: text;
    background-clip: text;
    color: transparent;
  }
  .subtitle {
    color: var(--muted);
    margin: 0 0 22px;
    font-size: clamp(14px, 1.4vw, 18px);
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 14px;
  }
  .row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 14px 16px;
    border: 1px solid var(--line);
    border-radius: 12px;
    background: rgba(2,6,23,.4);
  }
  .row .k {
    color: var(--muted);
    font-size: 12px;
    text-transform: uppercase;
    letter-spacing: .14em;
  }
  .row .v {
    margin-top: 4px;
    font-size: clamp(14px, 1.3vw, 18px);
    font-weight: 600;
    word-break: break-word;
  }
  .pill {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 4px 10px;
    border-radius: 999px;
    font-size: 12px;
    font-weight: 700;
    letter-spacing: .08em;
    text-transform: uppercase;
    border: 1px solid var(--line);
    background: rgba(15,23,42,.6);
  }
  .pill.ok    { color: var(--ok);   border-color: rgba(34,197,94,.4); }
  .pill.warn  { color: var(--warn); border-color: rgba(245,158,11,.4); }
  .pill.err   { color: var(--err);  border-color: rgba(239,68,68,.4); }
  .pill.activating { color: var(--warn); border-color: rgba(245,158,11,.4); }

  .touchline {
    margin-top: 18px;
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 12px 16px;
    border: 1px dashed var(--line);
    border-radius: 12px;
    color: var(--muted);
    font-size: 14px;
  }
  .touchline strong { color: var(--text); font-weight: 600; }
  .admin-link {
    margin-top: 12px;
    display: inline-flex;
    align-items: center;
    gap: 8px;
    color: var(--accent);
    text-decoration: none;
    border: 1px solid var(--line);
    border-radius: 999px;
    padding: 8px 12px;
    background: rgba(2,6,23,.35);
    font-size: 13px;
    font-weight: 700;
  }
  .admin-link:hover { border-color: var(--accent); }
  .admin-card {
    margin-top: 14px;
    display: block;
    padding: 14px 16px;
    border: 1px solid rgba(56,189,248,.35);
    border-radius: 14px;
    background: rgba(14,116,144,.14);
  }
  .admin-card .label {
    color: var(--muted);
    font-size: 12px;
    text-transform: uppercase;
    letter-spacing: .14em;
  }
  .admin-card .url {
    margin-top: 4px;
    color: var(--text);
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: clamp(16px, 1.8vw, 24px);
    font-weight: 800;
    word-break: break-all;
  }
  .admin-card .hint { margin-top: 4px; color: var(--muted); font-size: 13px; }
  .admin-card .button {
    color: #03131f;
    background: linear-gradient(90deg, var(--accent), var(--accent2));
    border-radius: 999px;
    padding: 11px 15px;
    text-decoration: none;
    font-weight: 900;
    white-space: nowrap;
    box-shadow: 0 10px 30px rgba(56,189,248,.22);
  }

  .gear {
    position: absolute;
    top: 18px;
    right: 18px;
    width: 64px;
    height: 64px;
    border-radius: 50%;
    background: rgba(2,6,23,.6);
    border: 1px solid var(--line);
    display: grid;
    place-items: center;
    cursor: pointer;
    transition: transform .15s ease, background .15s ease;
    z-index: 50;
    touch-action: manipulation;
    pointer-events: auto;
  }
  .gear:hover, .gear:active { background: rgba(56,189,248,.25); transform: rotate(30deg); }
  .gear svg { width: 28px; height: 28px; stroke: var(--accent); fill: none; stroke-width: 1.8; pointer-events: none; }
  .gear#calGear { right: 92px; }
  .gear#calGear:hover, .gear#calGear:active { transform: rotate(0deg); background: rgba(234,179,8,.25); }
  .gear#calGear svg { width: 24px; height: 24px; fill: var(--accent); stroke: none; }

  /* Modal */
  .modal-back {
    position: fixed;
    inset: 0;
    background: rgba(2,6,23,.72);
    backdrop-filter: blur(6px);
    display: none;
    align-items: center;
    justify-content: center;
    z-index: 100;
  }
  .modal-back.on { display: flex; }
  .modal {
    width: min(720px, 92vw);
    max-height: 86vh;
    overflow: auto;
    background: var(--bg2);
    border: 1px solid var(--line);
    border-radius: 16px;
    padding: 28px;
    box-shadow: 0 30px 80px rgba(0,0,0,.6);
  }
  .modal h2 {
    margin: 0 0 4px;
    font-size: 22px;
    font-weight: 700;
  }
  .modal .sub { color: var(--muted); margin-bottom: 18px; font-size: 14px; }
  .device {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 12px 14px;
    border: 1px solid var(--line);
    border-radius: 10px;
    margin-bottom: 8px;
    cursor: none;
    transition: border-color .15s ease, background .15s ease;
  }
  .device:hover { background: rgba(56,189,248,.06); }
  .device.selected { border-color: var(--accent); background: rgba(56,189,248,.12); }
  .device .name { font-weight: 600; }
  .device .path { color: var(--muted); font-size: 12px; }
  .device .pick { margin-left: auto; }

  .testpad {
    margin: 16px 0;
    height: 110px;
    border: 1px dashed var(--accent);
    border-radius: 10px;
    display: grid;
    place-items: center;
    color: var(--accent);
    font-size: 14px;
    background: rgba(56,189,248,.05);
    user-select: none;
  }
  .actions {
    display: flex;
    justify-content: flex-end;
    gap: 10px;
    margin-top: 18px;
  }
  button {
    background: rgba(2,6,23,.6);
    color: var(--text);
    border: 1px solid var(--line);
    border-radius: 10px;
    padding: 10px 18px;
    font-size: 14px;
    font-weight: 600;
    cursor: none;
  }
  button.primary { background: linear-gradient(90deg, var(--accent), var(--accent2)); color: #002133; border: none; }
  button:hover { background: rgba(56,189,248,.12); }
  button.primary:hover { filter: brightness(1.05); }

  .pulse {
    animation: pulse 2.4s ease-in-out infinite;
  }
  @keyframes pulse {
    0%,100% { opacity: .55; }
    50% { opacity: 1; }
  }

  .foot {
    margin-top: 18px;
    color: var(--muted);
    font-size: 12px;
    text-align: right;
    letter-spacing: .04em;
  }
</style>
</head>
<body>
  <div class="wrap">
    <div class="card">
      <div class="brand">
        <span class="dot pulse"></span>
        <span class="name">Screentra Cast</span>
        <span class="role" id="role">Digital Signage Player</span>
      </div>

      <div class="title" id="title">No layout assigned</div>
      <p class="subtitle" id="subtitle">Waiting for the server to push a layout to this display.</p>

      <div class="grid">
        <div class="row" style="flex-wrap:wrap; gap:10px;">
          <div style="flex:0 0 auto;">
            <div class="k">Status</div>
            <div class="v"><span class="pill ok" id="statusPill">CONNECTED</span></div>
          </div>
          <div class="k" id="lastSeen" style="text-align:right; flex:1 1 auto;">Last seen —</div>
        </div>
        <div class="row">
          <div>
            <div class="k">Server</div>
            <div class="v" id="serverUrl">—</div>
          </div>
          <div class="k" id="serverLatency">— ms</div>
        </div>
        <div class="row">
          <div>
            <div class="k">Hostname</div>
            <div class="v" id="hostname">—</div>
          </div>
          <div class="k">Role · player</div>
        </div>
        <div class="row">
          <div>
            <div class="k">Display</div>
            <div class="v" id="displayInfo">—</div>
          </div>
          <div class="k" id="displayIdx">idx —</div>
        </div>
        <div class="row" style="grid-column: span 2">
          <div>
            <div class="k">Client ID</div>
            <div class="v" id="clientId" style="font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 14px;">—</div>

          </div>
          <div class="k" id="assignedLayout">No layout assigned</div>
        </div>
        <div class="row" style="grid-column: span 2">
          <div>
            <div class="k">Pairing code</div>
            <div class="v" id="pairingCode" style="font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 24px; letter-spacing: .18em;">—</div>
          </div>
          <div class="k">Confirm this code on the server before adoption</div>
        </div>
      </div>

      <div class="touchline" id="touchline">
        Touchscreen <strong id="touchState">— detecting —</strong>
      </div>
      <div class="admin-card" id="adminCard">
        <div>
          <div class="label">Local admin / easy setup</div>
          <div class="url" id="adminUrl">http://this-device:3910/</div>
          <div class="hint">Displayed for setup only. Type this URL from a phone or laptop on the same LAN for status, logs, touch calibration, and CA repair.</div>
        </div>
      </div>

      <div class="foot" id="foot">Screentra Cast · build __BUILD__ · client __CLIENT_ID__</div>
      <div id="__dbg" style="position:absolute;bottom:4px;left:8px;font-size:10px;color:rgba(148,163,184,.5);font-family:ui-monospace,monospace;">JS starting…</div>

      <div class="gear" id="calGear" title="Run touchscreen calibration test"><svg viewBox="0 0 24 24"><path d="M12 2L9 9H2l5 4-2 8 7-5 7 5-2-8 5-4h-7z"/></svg></div><div class="gear" id="gear" title="Configure touchscreen">
        <svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z"/></svg>
      </div>
    </div>
  </div>

  <!-- Touchscreen configuration modal -->
  <div class="modal-back" id="modal">
    <div class="modal">
      <h2>Touchscreen configuration</h2>
      <p class="sub">Pick the device this display should use as its touch input. If auto-detect missed it, choose from the list below.</p>

      <div id="deviceList">Detecting…</div>

      <div class="testpad" id="testpad">Tap here to test</div>

      <div class="actions">
        <button id="cancelBtn">Cancel</button>
        <button id="rescanBtn">Rescan</button>
        <button class="primary" id="saveBtn">Save</button>
      </div>
    </div>
  </div>

  <script>
    // Bottom-left diagnostic: shows JS state so silent failures are visible.
    const __dbg = (m) => { const d = document.getElementById("__dbg"); if (d) d.textContent = m + " " + new Date().toISOString().slice(11,19); };
    window.addEventListener("error", e => __dbg("err " + (e.message || e)));
    window.addEventListener("unhandledrejection", e => __dbg("rej " + (e.reason && e.reason.message || e.reason || e)));
    const $ = (id) => document.getElementById(id);
    async function readTextBounded(response, maximum) {
      const reader = response.body && response.body.getReader ? response.body.getReader() : null;
      if (!reader) throw new Error('response body is unavailable');
      const decoder = new TextDecoder();
      let total = 0;
      let text = '';
      try {
        while (true) {
          const part = await reader.read();
          if (part.done) { text += decoder.decode(); return text; }
          const value = part.value || new Uint8Array();
          total += value.byteLength;
          if (total > maximum) {
            try { await reader.cancel(); } catch (_) {}
            throw new Error('response exceeds its size limit');
          }
          text += decoder.decode(value, { stream: true });
        }
      } finally {
        reader.releaseLock();
      }
    }
    let currentDevices = [];
    let selectedPath = null;

    async function refreshStatus() {
      try {
        const r = await fetch('/api/status.json', { cache: 'no-store' });
        if (!r.ok) return;
        const s = JSON.parse(await readTextBounded(r, 64 * 1024));
        if (s.display_index != null) document.title = 'Screentra Cast Player display ' + s.display_index;
        $('serverUrl').textContent = s.server_url || '—';
        $('hostname').textContent  = s.hostname || '—';
        $('clientId').textContent  = s.client_id || '—';
        $('pairingCode').textContent = s.pairing_code || '—';
        const localAdminUrl = (() => { try { const url = new URL(window.location.href); url.port = '3910'; url.pathname = '/'; url.search = ''; url.hash = ''; return url.href; } catch (_) { return 'http://localhost:3910/'; } })();
        const adminUrl = s.admin_url || (s.lan_ip ? ('http://' + s.lan_ip + ':3910/') : localAdminUrl);
        const adminUrlEl = $('adminUrl');
        if (adminUrlEl) adminUrlEl.textContent = adminUrl;
        $('lastSeen').textContent  = 'Last seen ' + (s.last_seen || '—');
        $('serverLatency').textContent = (s.server_latency_ms != null ? s.server_latency_ms + ' ms' : '— ms');
        $('displayIdx').textContent = 'idx ' + (s.display_index != null ? s.display_index : '—');
        $('displayInfo').textContent =
          (s.display_label || '—') +
          (s.display_resolution ? ' · ' + s.display_resolution : '') +
          (s.display_connector ? ' · ' + s.display_connector : '');
        $('role').textContent = s.role || 'Digital Signage Player';
        $('assignedLayout').textContent = s.assigned_layout_id
          ? 'Layout ' + s.assigned_layout_id.slice(0,8) + '…'
          : 'No layout assigned';

        const pill = $('statusPill');
        if (s.connection === 'online') { pill.textContent='CONNECTED'; pill.className='pill ok'; }
        else if (s.connection === 'stale') { pill.textContent='STALE'; pill.className='pill warn'; }
        else { pill.textContent='OFFLINE'; pill.className='pill err'; }

        const tl = $('touchline');
        if (s.touch_device) {
          tl.innerHTML = 'Touchscreen <strong>'+ s.touch_device +'</strong>' +
                         (s.touch_path ? ' <span style="color:var(--muted)">('+ s.touch_path +')</span>' : '') +
                         ' · <a style="color:var(--accent)" id="cfgLink" href="#">configure</a>';
          $('cfgLink').addEventListener('click', openModal);
        } else {
          tl.innerHTML = 'Touchscreen <strong>not detected</strong> · ' +
                         '<a style="color:var(--accent)" id="cfgLink" href="#">configure</a>';
          $('cfgLink').addEventListener('click', openModal);
        }

        $('foot').textContent = 'Screentra Cast · build ' + (s.build || '?') +
                                ' · display ' + (s.display_index != null ? s.display_index : '?') +
                                ' · port ' + (s.port || '?');
        __dbg('JS ok cid=' + (s.client_id || '-').slice(0, 12));
      } catch (e) {
        __dbg('JS err ' + (e && e.message || e));
      }
    }

    async function openModal() {
      $('modal').classList.add('on');
      await loadDevices();
    }
    function closeModal() { $('modal').classList.remove('on'); }

    async function loadDevices() {
      const list = $('deviceList');
      list.textContent = 'Detecting…';
      try {
        const r = await fetch('/api/touchscreen.json', { cache: 'no-store' });
        const data = JSON.parse(await readTextBounded(r, 64 * 1024));
        currentDevices = data.devices || [];
        selectedPath = data.selected || null;
        if (currentDevices.length === 0) {
          list.innerHTML = '<div class="sub">No input devices detected. Try Rescan.</div>';
          return;
        }
        list.innerHTML = '';
        for (const d of currentDevices) {
          const el = document.createElement('div');
          el.className = 'device' + ((selectedPath && d.path === selectedPath) ? ' selected' : (d.recommended ? ' selected' : ''));
          el.innerHTML = '<div><div class="name">' + d.name + '</div>' +
                         '<div class="path">' + d.path + (d.type ? ' · ' + d.type : '') + '</div></div>' +
                         '<div class="pick"><span class="pill ' + (d.recommended ? 'ok' : '') + '">' +
                         (d.recommended ? 'RECOMMENDED' : 'USE') + '</span></div>';
          el.addEventListener('click', () => {
            selectedPath = d.path;
            for (const c of list.children) c.classList.remove('selected');
            el.classList.add('selected');
          });
          list.appendChild(el);
          if (d.recommended && !selectedPath) selectedPath = d.path;
        }
      } catch (e) {
        list.innerHTML = '<div class="sub">Detection failed: ' + e + '</div>';
      }
    }

    async function saveSelection() {
      try {
        const r = await fetch('/api/touchscreen/select', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ path: selectedPath }),
        });
        if (r.ok) {
          closeModal();
          refreshStatus();
        } else {
          alert('Save failed: ' + r.status);
        }
      } catch (e) {
        alert('Save failed: ' + e);
      }
    }

    // Touch test pad
    $('testpad').addEventListener('pointerdown', (ev) => {
      ev.preventDefault();
      const r = ev.target.getBoundingClientRect();
      const x = Math.round((ev.clientX - r.left) / r.width  * 100);
      const y = Math.round((ev.clientY - r.top ) / r.height * 100);
      ev.target.textContent = 'Tapped at ' + x + '%, ' + y + '%';
      ev.target.style.background = 'rgba(34,197,94,.18)';
      setTimeout(() => {
        ev.target.style.background = '';
        ev.target.textContent = 'Tap here to test';
      }, 1200);
    });

    document.addEventListener('DOMContentLoaded', () => {
      $('gear').addEventListener('click', openModal);
      $('cancelBtn').addEventListener('click', closeModal);
      $('rescanBtn').addEventListener('click', loadDevices);
      $('saveBtn').addEventListener('click', saveSelection);
    });
    const __calBtn = document.getElementById('calibrateBtn');
    if (__calBtn) __calBtn.addEventListener('click', () => {
      // Open the calibration page in the same tab. The renderer serves
      // /touch-calibration.html which posts back to /api/touch-calibration.json.
      window.location.href = '/touch-calibration.html';
    });
    const __calGear = document.getElementById('calGear');
    if (__calGear) {
      __calGear.addEventListener('click', () => {
        if (confirm('Run touchscreen calibration test? You\'ll tap 4 corners, a grid, edge bars, then drag a circle.')) {
          window.location.href = '/touch-calibration.html';
        }
      });
    }
    // Wire the gear icon to open the touchscreen configuration modal.
    // Without this, tapping the gear icon (top-right, SVG) does nothing
    // because the cfgLink anchor is inside the touchline, not the gear.
    const __gear = document.getElementById('gear');
    if (__gear) __gear.addEventListener('click', openModal);

    refreshStatus();



    async function checkAssignedLayoutAndReload() {
      try {
        const r = await fetch('/assigned-layout.json?ts=' + Date.now(), { cache: 'no-store' });
        if (r.ok) {
          const txt = await readTextBounded(r, 4 * 1024 * 1024);
          if (txt && txt.trim() && txt.trim() !== '{}') {
            window.location.reload();
          }
        }
      } catch (e) {}
    }
    setInterval(refreshStatus, 4000);
    setInterval(checkAssignedLayoutAndReload, 5000);
    setTimeout(checkAssignedLayoutAndReload, 1200);

    // === Cursor auto-hide (3.5s default, configurable via /api/cursor-config.json) ===
    let __cursorIdle = Date.now();
    let __cursorHideSecs = 3.5;
    const __cursorShow = () => { __cursorIdle = Date.now(); document.documentElement.style.cursor = 'default'; };
    ['pointermove','pointerdown','pointerup','mousemove','mousedown','mouseup','touchstart','touchmove','wheel','keydown','scroll'].forEach(ev =>
      window.addEventListener(ev, __cursorShow, { capture: true, passive: true }));
    async function __cursorLoadConfig() {
      try {
        const r = await fetch('/api/cursor-config.json', { cache: 'no-store' });
        if (r.ok) { const c = JSON.parse(await readTextBounded(r, 64 * 1024)); __cursorHideSecs = Number(c.hide_secs) || 3.5; }
      } catch (e) {}
    }
    setInterval(() => {
      if (Date.now() - __cursorIdle > __cursorHideSecs * 1000) {
        document.documentElement.style.cursor = 'none';
      }
    }, 200);
    __cursorLoadConfig();

    // === Watchdog: chrome tab/renderer-process crashes silently on this
    // labwc/wayland box and leaves the page black while still capturing
    // touch events. Force a full page reload every 5 min as a safety net
    // so the user recovers without manual intervention.
    setTimeout(() => { try { window.location.reload(); } catch (_e) {} }, 5 * 60 * 1000);
  </script>
</body>
</html>

PY_NOLAYOUT

# Substitute placeholder values into no-layout.html (build hash,
# client id). Done with sed so the heredoc above can stay single-quoted.
sed -i \
  -e "s/__BUILD__/$BUILD/g" \
  -e "s/__CLIENT_ID__/$CLIENT_ID/g" \
  "$INSTALL_DIR/no-layout.html"

cat > "$INSTALL_DIR/touch-calibration.html" <<'PY_CALIB'
<!doctype html>
<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, user-scalable=no">
<title>Screentra Cast Touchscreen Calibration Test</title>
<style>
  :root {
    --bg: #020617;
    --panel: #0f172a;
    --text: #e2e8f0;
    --muted: #94a3b8;
    --accent: #38bdf8;
    --accent2: #22d3ee;
    --ok: #22c55e;
    --warn: #eab308;
    --err: #ef4444;
    --line: #1e293b;
  }
  * { box-sizing: border-box; margin: 0; padding: 0; -webkit-tap-highlight-color: transparent; user-select: none; }
  html, body { height: 100%; background: var(--bg); color: var(--text); font-family: system-ui, -apple-system, "Segoe UI", Roboto, sans-serif; overflow: hidden; }
  body { display: grid; grid-template-rows: auto 1fr auto; }
  header { padding: 12px 24px; border-bottom: 1px solid var(--line); display: flex; align-items: center; gap: 16px; background: rgba(2,6,23,.7); }
  header .stage { font-size: 14px; color: var(--muted); }
  header .stage b { color: var(--accent); }
  header h1 { font-size: 16px; font-weight: 700; }
  header .spacer { flex: 1; }
  header button {
    background: rgba(15,23,42,.9); color: var(--text); border: 1px solid var(--line);
    border-radius: 8px; padding: 8px 14px; font-size: 13px; cursor: pointer; font-weight: 600;
  }
  header button.primary { background: var(--accent); color: #001020; border-color: var(--accent); }
  header button:hover { border-color: var(--accent); }
  main { position: relative; overflow: hidden; }
  .stage-canvas { position: absolute; inset: 0; touch-action: none; }
  .stage-canvas.grid-test { background: linear-gradient(180deg, #0b1226 0%, #050d1f 100%); }
  .stage-canvas.target { background: #000; }
  .stage-canvas.summary { background: linear-gradient(180deg, #050d1f 0%, #020617 100%); }
  .grid-cell { position: absolute; border: 2px solid rgba(255,255,255,.15); border-radius: 12px; display: grid; place-items: center; color: #fff; font-weight: 800; font-size: 24px; transition: background 120ms; touch-action: none; }
  .grid-cell.idle { background: rgba(56,189,248,.18); }
  .grid-cell.armed { background: rgba(234,179,8,.85); }
  .grid-cell.hit { background: rgba(34,197,94,.85); }
  .grid-cell.missed { background: rgba(239,68,68,.85); }
  .edge-bar { position: absolute; background: rgba(56,189,248,.4); border: 2px solid var(--accent); border-radius: 8px; display: grid; place-items: center; color: #fff; font-weight: 700; }
  .edge-bar.hit { background: rgba(34,197,94,.7); border-color: var(--ok); }
  .edge-bar.missed { background: rgba(239,68,68,.7); border-color: var(--err); }
  .hint { position: absolute; left: 50%; top: 16px; transform: translateX(-50%); padding: 8px 14px; background: rgba(2,6,23,.8); border-radius: 999px; font-size: 14px; color: var(--text); pointer-events: none; z-index: 100; }
  .hint b { color: var(--accent); }
  .summary-wrap { position: absolute; inset: 0; display: grid; place-items: center; padding: 24px; overflow-y: auto; }
  .summary-card { background: var(--panel); border: 1px solid var(--line); border-radius: 14px; padding: 24px; max-width: 720px; width: 100%; }
  .summary-card h2 { font-size: 24px; margin-bottom: 16px; }
  .summary-card h2.pass { color: var(--ok); }
  .summary-card h2.fail { color: var(--err); }
  .summary-row { display: flex; justify-content: space-between; padding: 8px 0; border-bottom: 1px solid var(--line); font-size: 14px; }
  .summary-row:last-child { border-bottom: none; }
  .summary-row .label { color: var(--muted); }
  .summary-row .value { color: var(--text); font-weight: 600; }
  .summary-actions { display: flex; gap: 10px; margin-top: 16px; }
  .summary-actions button { background: rgba(15,23,42,.9); color: var(--text); border: 1px solid var(--line); border-radius: 8px; padding: 10px 16px; font-size: 14px; cursor: pointer; font-weight: 600; flex: 1; }
  .summary-actions button.primary { background: var(--accent); color: #001020; border-color: var(--accent); }
  .progress { display: flex; gap: 6px; }
  .progress .dot { width: 10px; height: 10px; border-radius: 50%; background: var(--line); }
  .progress .dot.active { background: var(--accent); }
  .progress .dot.done { background: var(--ok); }
  .progress .dot.failed { background: var(--err); }
  .failures { background: rgba(239,68,68,.08); border: 1px solid rgba(239,68,68,.3); border-radius: 8px; padding: 12px; margin-top: 12px; font-size: 13px; max-height: 220px; overflow-y: auto; }
  .failures li { padding: 4px 0; color: var(--muted); list-style: none; }
  .failures li b { color: var(--err); margin-right: 6px; }
  .drag-line { position: absolute; pointer-events: none; background: var(--accent); height: 4px; transform-origin: 0 50%; border-radius: 2px; opacity: .9; }
  .drag-handle { position: absolute; width: 60px; height: 60px; border-radius: 50%; background: var(--accent); border: 3px solid #fff; transform: translate(-50%,-50%); pointer-events: none; }
  .drag-handle.start { background: var(--ok); }
  .drag-handle.end { background: var(--warn); }
</style>
</head>
<body>
<header>
  <div class="progress" id="progress">
    <div class="dot" data-stage="0"></div>
    <div class="dot" data-stage="1"></div>
    <div class="dot" data-stage="2"></div>
    <div class="dot" data-stage="3"></div>
    <div class="dot" data-stage="4"></div>
  </div>
  <h1>Touchscreen calibration</h1>
  <div class="stage" id="stageLabel">—</div>
  <div class="spacer"></div>
  <button id="backBtn">Back</button>
</header>
<main>
  <div id="canvas" class="stage-canvas"></div>
</main>

<script>
"use strict";
const $ = (id) => document.getElementById(id);
const canvas = $('canvas');

const results = {
  started_at: new Date().toISOString(),
  stages: {},
  pixel_drift_max: 0,
  corners_total: 0,
  corners_hit: 0,
  edge_dead_strips: [],
  drag_max_distance: 0,
  summary: 'pending',
  finished_at: null,
};

let currentStage = 0;
const dragState = { active: false, startX: 0, startY: 0, currentX: 0, currentY: 0, targetX: 0, targetY: 0 };

const STAGE_DEFS = [
  { id: 'corner',  label: 'Corners' },
  { id: 'grid',    label: 'Grid' },
  { id: 'edges',   label: 'Edges' },
  { id: 'drag',    label: 'Drag' },
  { id: 'summary', label: 'Result' },
];

const STAGE_HANDLERS = {
  corner: {
    enter: () => cornerEnter(),
    onTap: (x, y) => cornerTap(x, y),
  },
  grid: {
    enter: () => gridEnter(),
    onTap: (x, y) => gridTap(x, y),
  },
  edges: {
    enter: () => edgesEnter(),
    onTap: (x, y) => edgesTap(x, y),
  },
  drag: {
    enter: () => dragEnter(),
    onTap: (x, y) => dragTap(x, y),
    onMove: (x, y) => dragMove(x, y),
  },
  summary: {
    enter: () => summaryEnter(),
    onTap: () => {},
  },
};

function rect() {
  const main = document.querySelector('main');
  return { w: main.clientWidth, h: main.clientHeight };
}
function rand(min, max) { return Math.random() * (max - min) + min; }
function clearChildren(el) { while (el.firstChild) el.removeChild(el.firstChild); }
function showHint(html) {
  let h = document.getElementById('hint');
  if (!h) { h = document.createElement('div'); h.id = 'hint'; h.className = 'hint'; canvas.appendChild(h); }
  h.innerHTML = html;
}
function hideHint() { const h = document.getElementById('hint'); if (h) h.remove(); }

function setStage(idx) {
  currentStage = idx;
  const dotEls = document.querySelectorAll('#progress .dot');
  dotEls.forEach((d, i) => {
    d.className = 'dot';
    if (i < idx) {
      const s = results.stages[STAGE_DEFS[i].id];
      d.classList.add(s && s.summary === 'fail' ? 'failed' : 'done');
    } else if (i === idx) {
      d.classList.add('active');
    }
  });
  $('stageLabel').innerHTML = '<b>' + (idx+1) + '/' + STAGE_DEFS.length + '</b> · ' + STAGE_DEFS[idx].label;
  STAGE_HANDLERS[STAGE_DEFS[idx].id].enter();
}

canvas.addEventListener('pointerdown', (ev) => {
  ev.preventDefault();
  const sid = STAGE_DEFS[currentStage].id;
  if (sid === 'drag') {
    if (Math.hypot(ev.clientX - dragState.targetX, ev.clientY - dragState.targetY) < 60) {
      dragState.active = true;
      dragState.startX = dragState.currentX = ev.clientX;
      dragState.startY = dragState.currentY = ev.clientY;
      STAGE_HANDLERS.drag.onMove(ev.clientX, ev.clientY);
    }
    return;
  }
  STAGE_HANDLERS[sid].onTap(ev.clientX, ev.clientY);
}, { passive: false });

canvas.addEventListener('pointermove', (ev) => {
  if (!dragState.active) return;
  dragState.currentX = ev.clientX;
  dragState.currentY = ev.clientY;
  STAGE_HANDLERS.drag.onMove(ev.clientX, ev.clientY);
}, { passive: false });

canvas.addEventListener('pointerup', (ev) => {
  if (STAGE_DEFS[currentStage].id !== 'drag' || !dragState.active) return;
  dragState.active = false;
  const dist = Math.hypot(ev.clientX - dragState.targetX, ev.clientY - dragState.targetY);
  results.stages.drag = {
    passes: dist < 80 ? 1 : 0,
    fails:  dist < 80 ? 0 : 1,
    drag_max_distance: dist,
  };
  results.drag_max_distance = dist;
  finishStage();
}, { passive: false });

canvas.addEventListener('pointercancel', () => { dragState.active = false; }, { passive: true });

// === STAGE: Corner ===
let cornerState = null;
function cornerEnter() {
  canvas.className = 'stage-canvas target';
  clearChildren(canvas);
  const r = rect();
  const corners = [
    { x: 0,   y: 0,   label: 'TL' },
    { x: r.w, y: 0,   label: 'TR' },
    { x: r.w, y: r.h, label: 'BR' },
    { x: 0,   y: r.h, label: 'BL' },
  ];
  results.stages.corner = { passes: 0, fails: 0, hits: [], misses: [], total: 4 };
  results.corners_total = 4;
  results.corners_hit = 0;
  cornerState = { i: 0, corners };
  showHint('Tap each <b>corner</b> as it lights up');
  cornerShowNext();
}
function cornerShowNext() {
  clearChildren(canvas);
  if (cornerState.i >= cornerState.corners.length) { finishStage(); return; }
  const c = cornerState.corners[cornerState.i];
  const bar = document.createElement('div');
  bar.className = 'edge-bar armed';
  bar.style.left = (c.x - 50) + 'px';
  bar.style.top  = (c.y - 50) + 'px';
  bar.style.width = '100px';
  bar.style.height = '100px';
  bar.textContent = c.label;
  canvas.appendChild(bar);
  cornerState.active = { el: bar, expected: c, idx: cornerState.i };
  cornerState.timeout = setTimeout(() => {
    if (cornerState.active && cornerState.active.idx === cornerState.i) {
      bar.className = 'edge-bar missed';
      results.stages.corner.misses.push({ expected: c, reason: 'timeout' });
      results.stages.corner.fails++;
      cornerState.active = null;
      cornerState.i++;
      setTimeout(cornerShowNext, 800);
    }
  }, 4000);
}
function cornerTap(x, y) {
  const a = cornerState.active;
  if (!a) return;
  const dx = x - a.expected.x;
  const dy = y - a.expected.y;
  if (Math.abs(dx) <= 60 && Math.abs(dy) <= 60) {
    a.el.className = 'edge-bar hit';
    results.stages.corner.passes++;
    results.corners_hit++;
    results.stages.corner.hits.push({ x, y, expected: a.expected, drift_px: Math.hypot(dx, dy) });
    cornerState.active = null;
    if (cornerState.timeout) clearTimeout(cornerState.timeout);
    cornerState.i++;
    setTimeout(cornerShowNext, 600);
  } else {
    const dist = Math.hypot(dx, dy);
    if (dist > 30) results.pixel_drift_max = Math.max(results.pixel_drift_max, dist);
  }
}

// === STAGE: Grid ===
let gridState = null;
function gridEnter() {
  canvas.className = 'stage-canvas grid-test';
  clearChildren(canvas);
  const r = rect();
  const cols = 5, rows = 4;
  const padding = 60;
  const cellW = (r.w - padding * 2) / cols;
  const cellH = (r.h - padding * 2) / rows;
  const targets = [];
  for (let row = 0; row < rows; row++) {
    for (let col = 0; col < cols; col++) {
      targets.push({
        col, row,
        x: padding + col * cellW,
        y: padding + row * cellH,
        w: cellW - 8,
        h: cellH - 8,
      });
    }
  }
  // Shuffle
  for (let i = targets.length - 1; i > 0; i--) {
    const j = Math.floor(Math.random() * (i + 1));
    [targets[i], targets[j]] = [targets[j], targets[i]];
  }
  results.stages.grid = { passes: 0, fails: 0, hits: [], misses: [], total: targets.length };
  gridState = { i: 0, targets, cells: [], timer: null };
  showHint('Tap each <b>highlighted</b> cell');
  gridShowNext();
}
function gridShowNext() {
  clearChildren(canvas);
  gridState.cells = [];
  gridState.targets.forEach((t, idx) => {
    const cell = document.createElement('div');
    cell.className = 'grid-cell idle';
    cell.style.left = t.x + 'px';
    cell.style.top  = t.y + 'px';
    cell.style.width  = t.w + 'px';
    cell.style.height = t.h + 'px';
    canvas.appendChild(cell);
    gridState.cells.push(cell);
  });
  if (gridState.i >= gridState.targets.length) { finishStage(); return; }
  const ac = gridState.cells[gridState.i];
  if (ac) {
    ac.className = 'grid-cell armed';
    ac.textContent = (gridState.i + 1);
  }
  gridState.active = { idx: gridState.i, el: ac, expected: gridState.targets[gridState.i] };
  if (gridState.timer) clearTimeout(gridState.timer);
  gridState.timer = setTimeout(() => {
    if (gridState.active && gridState.active.idx === gridState.i) {
      if (gridState.active.el) gridState.active.el.className = 'grid-cell missed';
      results.stages.grid.misses.push({ idx: gridState.i, reason: 'timeout' });
      results.stages.grid.fails++;
      gridState.active = null;
      gridState.i++;
      setTimeout(gridShowNext, 600);
    }
  }, 5000);
}
function gridTap(x, y) {
  if (!gridState.active) return;
  const e = gridState.active.expected;
  if (x >= e.x && x <= e.x + e.w && y >= e.y && y <= e.y + e.h) {
    gridState.active.el.className = 'grid-cell hit';
    results.stages.grid.passes++;
    results.stages.grid.hits.push({ x, y, expected: e });
    gridState.active = null;
    if (gridState.timer) clearTimeout(gridState.timer);
    gridState.i++;
    setTimeout(gridShowNext, 400);
  } else {
    const cdx = x - (e.x + e.w/2);
    const cdy = y - (e.y + e.h/2);
    const dist = Math.hypot(cdx, cdy);
    if (dist > 20) results.pixel_drift_max = Math.max(results.pixel_drift_max, dist);
  }
}

// === STAGE: Edges ===
let edgeState = null;
function edgesEnter() {
  canvas.className = 'stage-canvas target';
  clearChildren(canvas);
  const r = rect();
  const edges = [
    { id: 'top',    x: r.w/2 - 200, y: 8,            w: 400, h: 60 },
    { id: 'right',  x: r.w - 68,    y: r.h/2 - 100,   w: 60,  h: 200 },
    { id: 'bottom', x: r.w/2 - 200, y: r.h - 68,      w: 400, h: 60 },
    { id: 'left',   x: 8,           y: r.h/2 - 100,   w: 60,  h: 200 },
  ];
  results.stages.edges = { passes: 0, fails: 0, hits: [], misses: [], total: 4 };
  results.edge_dead_strips = [];
  edgeState = { i: 0, edges };
  showHint('Tap each edge bar to confirm the <b>edge sensors work</b>');
  edgeShowNext();
}
function edgeShowNext() {
  clearChildren(canvas);
  if (edgeState.i >= edgeState.edges.length) { finishStage(); return; }
  const e = edgeState.edges[edgeState.i];
  const bar = document.createElement('div');
  bar.className = 'edge-bar armed';
  bar.style.left = e.x + 'px';
  bar.style.top  = e.y + 'px';
  bar.style.width  = e.w + 'px';
  bar.style.height = e.h + 'px';
  bar.textContent = e.id.toUpperCase();
  canvas.appendChild(bar);
  edgeState.active = { el: bar, expected: e, idx: edgeState.i };
  edgeState.timeout = setTimeout(() => {
    if (edgeState.active && edgeState.active.idx === edgeState.i) {
      bar.className = 'edge-bar missed';
      results.stages.edges.misses.push({ edge: e.id, reason: 'timeout' });
      results.stages.edges.fails++;
      results.edge_dead_strips.push({ edge: e.id, max_offset: 'timeout' });
      edgeState.active = null;
      edgeState.i++;
      setTimeout(edgeShowNext, 700);
    }
  }, 4500);
}
function edgesTap(x, y) {
  const a = edgeState.active;
  if (!a) return;
  const e = a.expected;
  if (x >= e.x - 8 && x <= e.x + e.w + 8 && y >= e.y - 8 && y <= e.y + e.h + 8) {
    a.el.className = 'edge-bar hit';
    results.stages.edges.passes++;
    results.stages.edges.hits.push({ x, y, edge: e.id });
    edgeState.active = null;
    if (edgeState.timeout) clearTimeout(edgeState.timeout);
    edgeState.i++;
    setTimeout(edgeShowNext, 500);
  } else {
    const cdx = x - (e.x + e.w/2);
    const cdy = y - (e.y + e.h/2);
    const dist = Math.hypot(cdx, cdy);
    if (dist > 30) results.pixel_drift_max = Math.max(results.pixel_drift_max, dist);
  }
}

// === STAGE: Drag ===
function dragEnter() {
  canvas.className = 'stage-canvas target';
  clearChildren(canvas);
  const r = rect();
  dragState.startX   = r.w * 0.2;
  dragState.startY   = r.h * 0.5;
  dragState.targetX  = r.w * 0.8;
  dragState.targetY  = r.h * 0.5;
  dragState.currentX = dragState.startX;
  dragState.currentY = dragState.startY;
  const start = document.createElement('div');
  start.id = 'dragStart';
  start.className = 'drag-handle start';
  const end = document.createElement('div');
  end.id = 'dragEnd';
  end.className = 'drag-handle end';
  canvas.appendChild(start);
  canvas.appendChild(end);
  dragMove(0, 0);
  showHint('Press the <b>green</b> circle and drag to the <b>yellow</b> circle');
}
function dragTap(x, y) {
  // intentionally no-op; drag uses pointerdown/up for state
}
function dragMove(x, y) {
  const s = document.getElementById('dragStart');
  const e = document.getElementById('dragEnd');
  if (s) { s.style.left = dragState.startX + 'px'; s.style.top = dragState.startY + 'px'; }
  if (e) { e.style.left = dragState.targetX + 'px'; e.style.top = dragState.targetY + 'px'; }
  const existing = document.getElementById('dragLine');
  if (existing) existing.remove();
  if (dragState.active) {
    const line = document.createElement('div');
    line.id = 'dragLine';
    line.className = 'drag-line';
    const dx = dragState.currentX - dragState.startX;
    const dy = dragState.currentY - dragState.startY;
    const len = Math.hypot(dx, dy);
    const angle = Math.atan2(dy, dx) * 180 / Math.PI;
    line.style.left = dragState.startX + 'px';
    line.style.top  = dragState.startY + 'px';
    line.style.width = len + 'px';
    line.style.transform = 'rotate(' + angle + 'deg)';
    canvas.appendChild(line);
  }
}

// === STAGE: Summary ===
function summaryEnter() {
  canvas.className = 'stage-canvas summary';
  clearChildren(canvas);
  hideHint();
  results.finished_at = new Date().toISOString();

  const totalPass = Object.values(results.stages).reduce((a, s) => a + (s.passes || 0), 0);
  const totalFail = Object.values(results.stages).reduce((a, s) => a + (s.fails || 0), 0);
  const hit_rate = totalPass + totalFail > 0 ? (totalPass / (totalPass + totalFail) * 100).toFixed(1) : '0';

  const cornerPass = (results.stages.corner?.passes || 0) >= 4;
  const gridPass   = (results.stages.grid?.passes || 0)   >= 20;
  const edgePass   = (results.stages.edges?.passes || 0)  >= 4;
  const dragPass   = (results.stages.drag?.passes || 0)   >= 1;
  const driftPass  = results.pixel_drift_max < 50;
  results.summary = (cornerPass && gridPass && edgePass && dragPass && driftPass) ? 'pass' : 'fail';

  const wrap = document.createElement('div');
  wrap.className = 'summary-wrap';
  const card = document.createElement('div');
  card.className = 'summary-card';
  card.innerHTML = `
    <h2 class="${results.summary}">${results.summary === 'pass' ? '✓ Calibration PASS' : '✗ Calibration FAIL'}</h2>
    <div class="summary-row"><span class="label">Corners</span><span class="value">${results.corners_hit}/${results.corners_total}</span></div>
    <div class="summary-row"><span class="label">Grid cells</span><span class="value">${results.stages.grid?.passes || 0}/${results.stages.grid?.total || 20}</span></div>
    <div class="summary-row"><span class="label">Edge strips</span><span class="value">${results.stages.edges?.passes || 0}/4</span></div>
    <div class="summary-row"><span class="label">Drag accuracy</span><span class="value">${(results.drag_max_distance || 0).toFixed(1)} px</span></div>
    <div class="summary-row"><span class="label">Pixel drift (max)</span><span class="value">${results.pixel_drift_max.toFixed(1)} px</span></div>
    <div class="summary-row"><span class="label">Hit rate</span><span class="value">${hit_rate}%</span></div>
    <div class="summary-row"><span class="label">Edge dead strips</span><span class="value">${results.edge_dead_strips.length ? results.edge_dead_strips.map(d => d.edge).join(', ') : 'none'}</span></div>
    ${results.summary === 'fail' ? '<ul class="failures" id="failList"></ul>' : ''}
    <div class="summary-actions">
      <button id="rerunBtn">Run again</button>
      <button id="sendBtn">Save result</button>
      <button class="primary" id="doneBtn">Done</button>
    </div>
  `;
  wrap.appendChild(card);
  canvas.appendChild(wrap);

  if (results.summary === 'fail') {
    const list = $('failList');
    [
      ['corner', results.stages.corner?.misses, m => m.expected?.label],
      ['grid',   results.stages.grid?.misses,   m => m.idx + 1],
      ['edges',  results.stages.edges?.misses,  m => m.edge],
    ].forEach(([stage, misses, fmt]) => {
      if (!misses) return;
      misses.forEach(m => {
        const li = document.createElement('li');
        li.innerHTML = `<b>${stage} ${fmt(m)}</b> ${m.reason}`;
        list.appendChild(li);
      });
    });
  }
  $('rerunBtn').addEventListener('click', () => {
    results.stages = {};
    results.pixel_drift_max = 0;
    results.corners_total = 0;
    results.corners_hit = 0;
    results.edge_dead_strips = [];
    results.drag_max_distance = 0;
    results.summary = 'pending';
    results.started_at = new Date().toISOString();
    results.finished_at = null;
    setStage(0);
  });
  $('sendBtn').addEventListener('click', saveResult);
  $('doneBtn').addEventListener('click', () => {
    if (window.opener) window.close();
    else window.location.href = '/';
  });
}

function finishStage() {
  hideHint();
  document.querySelectorAll('#progress .dot').forEach((d, i) => {
    if (i <= currentStage) {
      d.classList.add('done');
      d.classList.remove('active');
    }
  });
  setTimeout(() => {
    const next = currentStage + 1;
    if (next < STAGE_DEFS.length) setStage(next);
    else setStage(STAGE_DEFS.length - 1);
  }, 800);
}

async function saveResult() {
  const sendBtn = $('sendBtn');
  if (sendBtn) { sendBtn.disabled = true; sendBtn.textContent = 'Saving…'; }
  try {
    const r = await fetch('/api/touch-calibration.json', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(results),
    });
    if (!r.ok) throw new Error('HTTP ' + r.status);
    if (sendBtn) { sendBtn.textContent = '✓ Saved'; }
  } catch (e) {
    if (sendBtn) { sendBtn.textContent = '✗ Save failed'; sendBtn.disabled = false; }
  }
}

$('backBtn').addEventListener('click', () => {
  if (window.history.length > 1) window.history.back();
  else window.location.href = '/';
});

results.max_touch_points = (navigator.maxTouchPoints || 1);
results.user_agent = navigator.userAgent;
results.viewport = { w: window.innerWidth, h: window.innerHeight };

setStage(0);
</script>
</body>
</html>
PY_CALIB


cat > "$RENDERER" <<'PY_RENDERER'
#!/usr/bin/env python3
"""Screentra Cast cached player renderer.

Serves a local browser renderer from cached heartbeat config/layout files.
This lets a player continue displaying its assigned layout when the server or LAN is unavailable.
"""
import argparse
import json
import mimetypes
import os
import sys
import urllib.error
import urllib.parse
import urllib.request
import socket
import ssl
import stat
import tempfile
import time
import hashlib
import hmac
import secrets
import base64
import threading
import selectors
import tarfile
import math
import shutil
import signal
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

MAX_REQUEST_BODY_BYTES = 1 << 20
MAX_JSON_FILE_BYTES = 1 << 20
MAX_DATA_PROXY_BYTES = 4 * 1024 * 1024
MAX_BACKUP_DOWNLOAD_BYTES = 256 * 1024 * 1024
MAX_CACHED_ASSET_BYTES = 16 * 1024 * 1024
MAX_INPUT_DEVICE_FILE_BYTES = 256 * 1024
MAX_TOUCH_DEVICES = 128
MAX_DISPLAY_OUTPUTS = 32
MAX_TOUCH_NAME_BYTES = 128
MAX_SYSTEM_METRICS_BYTES = 64 * 1024
MAX_GPU_HELPER_OUTPUT_BYTES = 64 * 1024
MAX_ERROR_BYTES = 512
MAX_STATIC_HTML_BYTES = 2 * 1024 * 1024
WEATHER_ICON_SLUGS = frozenset({
    'clear-day', 'clear-night', 'mostly-clear-day', 'mostly-clear-night',
    'partly-cloudy-day', 'partly-cloudy-night', 'overcast-day', 'overcast-night',
    'fog-day', 'fog-night', 'overcast-day-fog', 'overcast-night-fog',
    'drizzle', 'extreme-drizzle', 'rain', 'extreme-rain', 'snow', 'extreme-snow',
    'partly-cloudy-day-rain', 'partly-cloudy-night-rain',
    'overcast-day-rain', 'overcast-night-rain', 'extreme-day-rain',
    'extreme-night-rain', 'thunderstorms-day', 'thunderstorms-night',
    'thunderstorms-day-hail', 'thunderstorms-night-hail',
    'extreme-thunderstorms-day', 'extreme-thunderstorms-night',
})


def _bound_text(value: str | None, maximum: int) -> str:
    if value is None:
        return ''
    encoded = str(value).encode('utf-8', errors='replace')
    return encoded[:maximum].decode('utf-8', errors='ignore')


def _geometry_is_fraction(x, y, w, h) -> bool:
    """Fractions iff all values are finite and in [0,1]; 1 is included and negative, missing or >1 means percent.

    A 1%×1% top-left widget is indistinguishable from a full-canvas fraction (accepted because editor minimum size
    exceeds 1%); all-zero is fractional, though callers keep their positive-size rescale guard.
    """
    return all(math.isfinite(value) and 0 <= value <= 1 for value in (x, y, w, h))


def _read_bounded_path(path: Path, maximum: int) -> str:
    with path.open('rb') as handle:
        return handle.read(maximum).decode('utf-8', errors='replace')


def client_pairing_code(client_id):
    """Return the short physical-confirmation code for a client ID."""
    digest = hashlib.sha256(b'screentra-cast-pairing-v1\0' + str(client_id).encode('utf-8')).digest()
    return f'{int.from_bytes(digest[:4], "big") % 1_000_000:06d}'


def _ensure_real_directory(path: Path, create: bool = False) -> bool:
    absolute = Path(os.path.abspath(os.fspath(path)))
    current = Path(absolute.anchor)
    for part in absolute.parts[1:]:
        current /= part
        try:
            metadata = os.lstat(current)
        except FileNotFoundError:
            if not create:
                return False
            current.mkdir()
            metadata = os.lstat(current)
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
            raise ValueError('renderer cache directory is not a real directory')
    return True


def _read_real_file(path: Path, maximum: int = MAX_JSON_FILE_BYTES) -> bytes:
    absolute = Path(os.path.abspath(os.fspath(path)))
    current = Path(absolute.anchor)
    for part in absolute.parts[1:]:
        current /= part
        metadata = os.lstat(current)
        if stat.S_ISLNK(metadata.st_mode):
            raise ValueError('renderer cache path contains a symlink')
    descriptor = os.open(absolute, os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0))
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > maximum:
            raise ValueError('renderer cache file is not bounded')
        raw = os.read(descriptor, maximum + 1)
    finally:
        os.close(descriptor)
    if len(raw) > maximum:
        raise ValueError('renderer cache file exceeds its bound')
    return raw


def _atomic_write_text(path: Path, text: str, mode: int = 0o600) -> None:
    _ensure_real_directory(path.parent, create=True)
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=f'.{path.name}.', suffix='.tmp', dir=str(path.parent)
    )
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, 'w', encoding='utf-8') as handle:
            handle.write(text)
        os.chmod(temporary, mode)
        os.replace(temporary, path)
        temporary = None
    finally:
        if temporary is not None:
            try:
                temporary.unlink()
            except FileNotFoundError:
                pass


def _read_json_file(path: Path, default):
    try:
        return _parse_request_json(_read_real_file(path).decode('utf-8'))
    except Exception:
        return default


def _reject_duplicate_json_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('duplicate JSON object key')
        result[key] = value
    return result


def _parse_request_json(text: str) -> dict:
    value = json.loads(
        text,
        object_pairs_hook=_reject_duplicate_json_keys,
        parse_constant=lambda _: (_ for _ in ()).throw(ValueError('non-standard JSON constant')),
    )
    if not isinstance(value, dict):
        raise ValueError('request JSON must be an object')
    return value


def _require_request_fields(payload: dict, allowed: set[str]) -> None:
    unknown = set(payload) - allowed
    if unknown:
        raise ValueError('request contains unsupported fields')


def _validate_login_payload(payload: dict) -> tuple[str, str]:
    username = payload.get('username')
    password = payload.get('password')
    if not isinstance(username, str) or not 1 <= len(username) <= 128:
        raise ValueError('username must be a bounded string')
    if not isinstance(password, str) or not 1 <= len(password) <= 256:
        raise ValueError('password must be a bounded string')
    return username, password


def _request_body(handler) -> str:
    raw_length = handler.headers.get('Content-Length')
    if raw_length is None:
        length = 0
    else:
        try:
            length = int(raw_length)
        except (TypeError, ValueError):
            raise ValueError('invalid Content-Length')
    if length < 0:
        raise ValueError('invalid Content-Length')
    if length > MAX_REQUEST_BODY_BYTES:
        raise OverflowError('request body too large')
    return handler.rfile.read(length).decode('utf-8') if length else '{}'


# === no-layout & touchscreen endpoints =====================================
import urllib.request as _ur
import subprocess as _sp
from datetime import datetime as _dt, timezone as _tz


def _iso_now() -> str:
    return _dt.now(_tz.utc).isoformat()

# Linux input.h ABS_* bit numbers. The EV_ABS bitmask in /proc/bus/input/devices
# (B: ABS=...) is a hex bitmask, so we test these by reading the bit at position
# N. These are the canonical "this is a touchscreen / multi-touch surface" bits.
_ABS_MT_POSITION_X = 53
_ABS_MT_POSITION_Y = 54
_ABS_MT_SLOT       = 47
_ABS_MT_TOUCH_MAJOR = 48
_ABS_X = 0
_ABS_Y = 1


def _udev_has_touchscreen_property(dev_path: str) -> bool:
    """Return True if udev marks dev_path as a touchscreen.

    udev sets ID_INPUT_TOUCHSCREEN=1 via libinput for any device that
    libinput classifies as a touchscreen. This is the most reliable
    detection: it works for HID-class, USB-class, and I2C-HID devices
    regardless of the device name.
    """
    try:
        completed = _sp.run(
            ['udevadm', 'info', '--query=property', '--name=' + dev_path],
            stdout=_sp.PIPE, stderr=_sp.DEVNULL, timeout=2, text=True, check=False,
        )
        out = _bound_text(completed.stdout or '', MAX_INPUT_DEVICE_FILE_BYTES)
        for line in out.splitlines():
            if line.startswith('ID_INPUT_TOUCHSCREEN=1'):
                return True
    except Exception:
        return False
    return False


def _is_touch_bitmask(abs_bits: str) -> bool:
    """True if the ABS= hex bitmask indicates a touchscreen."""
    try:
        bits = int(abs_bits, 16)
    except (TypeError, ValueError):
        return False
    has_mt = (
        (bits >> _ABS_MT_POSITION_X) & 1
        and (bits >> _ABS_MT_POSITION_Y) & 1
        and (bits >> _ABS_MT_SLOT) & 1
    )
    has_single = (
        (bits >> _ABS_X) & 1
        and (bits >> _ABS_Y) & 1
    )
    return has_mt or has_single


def _is_touch_eligible(d: dict) -> bool:
    """Combine multiple signals to decide whether a device is a touchscreen.

    In order of trust:
      1. udev's ID_INPUT_TOUCHSCREEN — set by libinput, the project standard.
      2. ABS bitmask contains ABS_MT_POSITION_X/Y/_SLOT (multi-touch surface).
      3. The kernel name contains "Touch" or "touch" (some vendors put it in name).
    Each handler event path is checked independently so a multi-function device
    (e.g. USB audio + touch) is offered correctly.
    """
    hs = (d.get('handlers') or '').split()
    absbits = d.get('abs') or ''
    name = d.get('name') or ''
    has_touch_name = 'Touch' in name or 'touch' in name.lower()
    has_touch_abs  = _is_touch_bitmask(absbits)
    for h in hs:
        if not h.startswith('event'):
            continue
        if _udev_has_touchscreen_property('/dev/input/' + h):
            return True
        if has_touch_abs or has_touch_name:
            return True
    return False


def _nl_detect_touch_devices():
    devs = []
    p = Path('/proc/bus/input/devices')
    if not p.exists():
        return devs
    try:
        raw_devices = _read_real_file(p, MAX_INPUT_DEVICE_FILE_BYTES).decode('utf-8', errors='replace')
    except Exception:
        return devs
    cur = {}
    for line in raw_devices.splitlines():
        if not line.strip():
            if cur:
                devs.append(cur); cur = {}
            continue
        if line.startswith('N:'):
            cur['name'] = _bound_text(line.split('N:', 1)[1].strip().lstrip('Name=').strip('"'), MAX_TOUCH_NAME_BYTES)
        elif line.startswith('H:'):
            cur.setdefault('handlers', '')
            cur['handlers'] += ' ' + line.split('H:', 1)[1].strip()
        elif line.startswith('B:') and 'EV=' in line:
            try:
                cur['ev'] = line.split('B:EV=', 1)[1].split()[0]
            except Exception:
                cur['ev'] = ''
        elif line.startswith('B:') and 'ABS=' in line:
            try:
                cur['abs'] = line.split('B:ABS=', 1)[1].split()[0]
            except Exception:
                cur['abs'] = ''
    if cur:
        devs.append(cur)
    out = []
    for d in devs:
        hs = (d.get('handlers') or '').split()
        absbits = d.get('abs') or ''
        ev = d.get('ev') or ''
        name = d.get('name') or '?'
        if not hs or not _is_touch_eligible(d):
            continue
        for h in hs:
            if not h.startswith('event'):
                continue
            dev_path = '/dev/input/' + h
            recommended = _udev_has_touchscreen_property(dev_path)
            reason = 'udev ID_INPUT_TOUCHSCREEN=1'
            if not recommended and (has_touch_abs := _is_touch_bitmask(absbits)):
                recommended = True
                reason = 'ABS_MT_POSITION_X/Y/_SLOT multi-touch surface'
            elif not recommended and ('Touch' in name or 'touch' in name.lower()):
                recommended = True
                reason = 'name contains "Touch"'
            out.append({
                'name': name,
                'path': dev_path,
                'type': 'touchscreen' if recommended else 'input',
                'recommended': recommended,
                'reason': reason,
            })
            if len(out) >= MAX_TOUCH_DEVICES:
                return out
    out.sort(key=lambda x: (not x['recommended'], x['name']))
    return out

def _lan_ip_for_admin(server_url: str | None) -> str | None:
    try:
        parsed = urllib.parse.urlparse(server_url or '')
        host = parsed.hostname
        port = parsed.port or (443 if parsed.scheme == 'https' else 3000)
        if host:
            # Prefer a UDP route lookup; it does not send packets but asks the
            # kernel which local source IP would reach the configured server.
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
                sock.settimeout(0.5)
                sock.connect((host, port))
                ip = sock.getsockname()[0]
                if ip and not ip.startswith('127.'):
                    return ip
    except Exception:
        pass
    try:
        completed = _sp.run(['hostname', '-I'], stdout=_sp.PIPE, stderr=_sp.DEVNULL, text=True, timeout=2, check=False)
        out = _bound_text(completed.stdout or '', 4096).split()
        for ip in out:
            if ip and not ip.startswith('127.') and ':' not in ip:
                return ip
    except Exception:
        pass
    return None

def _nl_status():
    cid_path = Path.home() / '.local/share/screentra-client/client-id'
    srv_path = Path.home() / '.local/share/screentra-client/server'
    try:
        client_id = _read_real_file(cid_path, 4096).decode('utf-8').strip() if cid_path.exists() else None
    except Exception:
        client_id = None
    try:
        server_url = _read_real_file(srv_path, 4096).decode('utf-8').strip() if srv_path.exists() else 'unknown'
    except Exception:
        server_url = 'unknown'
    last_path = Handler.cache_dir / 'last-heartbeat.json'
    last_seen = connection = last_layout = None
    if last_path.exists():
        try:
            last = _read_json_file(last_path, {})
            last_seen = last.get('at')
            connection = last.get('connection', 'offline')
            last_layout = last.get('assigned_layout_id')
        except Exception:
            pass
    disp_path = Handler.cache_dir / f'display-{int(os.environ.get("RIPLEY_DISPLAY_INDEX", "0"))}.json'
    label = connector = resolution = None
    if disp_path.exists():
        try:
            d = _read_json_file(disp_path, {})
            label = d.get('label') or d.get('connector')
            connector = d.get('connector')
            w = d.get('width'); h = d.get('height')
            if w and h:
                resolution = f'{w}\u00d7{h}'
        except Exception:
            pass
    touch_pref = Handler.cache_dir / 'touch-device.json'
    selected = None
    if touch_pref.exists():
        try:
            selected = _read_json_file(touch_pref, {}).get('path')
        except Exception:
            pass
    devs = _nl_detect_touch_devices()
    touch_dev = None
    for d in devs:
        if d['path'] == selected:
            touch_dev = d['name']; break
    if not touch_dev and devs:
        touch_dev = devs[0]['name']
    display_index_for_layout = int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0'))
    layout_status_file = Handler.cache_dir / f'assigned-layout-display-{display_index_for_layout}.json'
    if display_index_for_layout == 0 and not layout_status_file.exists():
        layout_status_file = Handler.cache_dir / 'assigned-layout.json'
    if layout_status_file.exists():
        try:
            last_layout = _read_json_file(layout_status_file, {}).get('id')
        except Exception:
            pass
    else:
        last_layout = None
    lan_ip = _lan_ip_for_admin(server_url)
    return {
        'screentra_client_client': True,
        'client_installed': True,
        'client_id': client_id,
        'identity_source': 'persistent_client_id',
        'server_url': server_url,
        'hostname': socket.gethostname() if 'socket' in dir() else os.uname().nodename,
        'lan_ip': lan_ip,
        'admin_port': 3910,
        'admin_url': ('http://' + lan_ip + ':3910/') if lan_ip else None,
        'role': 'player',
        'port': int(os.environ.get('RIPLEY_RENDER_PORT', str(int(os.environ.get('RIPLEY_RENDER_BASE_PORT','3900')) + int(os.environ.get('RIPLEY_DISPLAY_INDEX','0'))))),
        'display_index': int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0')),
        'display_label': label,
        'display_connector': connector,
        'display_resolution': resolution,
        'last_seen': last_seen,
        'connection': connection or 'offline',
        'assigned_layout_id': last_layout,
        'touch_device': touch_dev,
        'touch_path': selected,
        'build': os.environ.get('RIPLEY_BUILD', 'dev'),
    }


# === local admin / easy-setup page ===========================================

def _bounded_run(args, timeout=5, stdout_max=12000, stderr_max=4000, env=None):
    process = _sp.Popen(args, stdout=_sp.PIPE, stderr=_sp.PIPE, env=env)
    selector = selectors.DefaultSelector()
    assert process.stdout is not None and process.stderr is not None
    selector.register(process.stdout, selectors.EVENT_READ, ('stdout', stdout_max))
    selector.register(process.stderr, selectors.EVENT_READ, ('stderr', stderr_max))
    buffers = {'stdout': bytearray(), 'stderr': bytearray()}
    deadline = time.monotonic() + timeout
    try:
        while selector.get_map():
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise _sp.TimeoutExpired(args, timeout)
            for key, _ in selector.select(remaining):
                stream_name, maximum = key.data
                chunk = os.read(key.fileobj.fileno(), maximum + 1)
                if not chunk:
                    selector.unregister(key.fileobj)
                    key.fileobj.close()
                    continue
                buffers[stream_name].extend(chunk)
                if len(buffers[stream_name]) > maximum:
                    raise ValueError(f'{stream_name} exceeds its bound')
        returncode = process.wait(timeout=max(deadline - time.monotonic(), 0.001))
        return returncode, {
            name: bytes(value).decode('utf-8', errors='replace')
            for name, value in buffers.items()
        }
    except BaseException:
        if process.poll() is None:
            process.kill()
        try:
            process.wait(timeout=1)
        except Exception:
            pass
        raise
    finally:
        selector.close()
        for stream in (process.stdin, process.stdout, process.stderr):
            if stream is not None:
                try:
                    stream.close()
                except Exception:
                    pass


def _safe_run(args, timeout=5, env=None):
    try:
        code, output = _bounded_run(args, timeout=timeout, env=env)
        return {'ok': code == 0, 'code': code, 'stdout': output['stdout'], 'stderr': output['stderr']}
    except Exception as e:
        return {'ok': False, 'code': None, 'stdout': '', 'stderr': _bound_text(str(e), MAX_ERROR_BYTES)}

def _client_config_path() -> Path:
    return Handler.cache_dir.parent / 'config.json'

def _load_display_governance() -> dict:
    cfg = {'installer_detected_max_displays': 1, 'max_displays': None, 'last_detected_displays': []}
    try:
        path = _client_config_path()
        if path.exists():
            data = _read_json_file(path, {})
            if isinstance(data, dict):
                cfg.update({k: data.get(k) for k in cfg if k in data})
    except Exception as e:
        cfg['error'] = _bound_text(str(e), MAX_ERROR_BYTES)
    try:
        installer = max(int(cfg.get('installer_detected_max_displays') or 1), 1)
    except Exception:
        installer = 1
    override = cfg.get('max_displays')
    try:
        active = min(installer, max(int(override), 1)) if override is not None else installer
    except Exception:
        active = installer
    cfg['installer_detected_max_displays'] = installer
    cfg['active_max_displays'] = max(1, min(active, 4))
    cfg['config_path'] = str(_client_config_path())
    return cfg

def _load_client_config() -> dict:
    path = _client_config_path()
    try:
        if path.exists():
            data = _read_json_file(path, {})
            if isinstance(data, dict):
                return data
    except Exception:
        pass
    return {}

def _write_client_config(cfg: dict) -> None:
    path = _client_config_path()
    _ensure_real_directory(path.parent, create=True)
    _atomic_write_text(path, json.dumps(cfg, indent=2))

def _write_display_count(max_displays) -> dict:
    cfg = _load_client_config()
    installer = max(int(cfg.get('installer_detected_max_displays') or 1), 1)
    override = None if max_displays is None else max(1, min(int(max_displays), installer, 4))
    cfg['installer_detected_max_displays'] = installer
    cfg['max_displays'] = override
    cfg.setdefault('last_detected_displays', [])
    _write_client_config(cfg)
    pending = Handler.cache_dir / 'pending-command.json'
    _ensure_real_directory(pending.parent, create=True)
    _atomic_write_text(pending, json.dumps({'action':'set_display_count','payload':{'max_displays': override},'requested_at':_iso_now(),'requested_by':'local-admin'}, indent=2))
    _safe_run(['systemctl', '--user', 'restart', 'screentra-client-heartbeat.service'], timeout=6)
    actor = _safe_run(['systemctl', '--user', 'start', 'screentra-client-actor.service'], timeout=6)
    gov = _load_display_governance()
    return {'ok': True, 'max_displays': override, 'active_max_displays': gov['active_max_displays'], 'installer_detected_max_displays': installer, 'actor_start': actor}

def _resolve_touch_name(device_path: str | None, device_name: str | None = None) -> str | None:
    if device_name:
        return str(device_name)
    for dev in _nl_detect_touch_devices():
        if dev.get('path') == device_path:
            return dev.get('name')
    return None

def _display_connectors_for_indexes(indexes: list[int]) -> list[str]:
    cfg = _load_client_config()
    displays = cfg.get('last_detected_displays') or []
    out = []
    for idx in indexes:
        for d in displays:
            try:
                if int(d.get('display_index', -1)) == int(idx):
                    c = d.get('connector') or d.get('label')
                    if c and c not in out:
                        out.append(str(c))
                    break
            except Exception:
                continue
    if not out:
        wlr = _wlr_outputs()
        wlr.sort(key=lambda o: o.get('name') or '')
        for idx in indexes:
            if 0 <= idx < len(wlr):
                c = wlr[idx].get('name')
                if c and c not in out:
                    out.append(str(c))
    return out

def _current_touch_binding() -> dict:
    cfg = _load_client_config()
    binding = cfg.get('touch_binding') if isinstance(cfg.get('touch_binding'), dict) else {}
    legacy = Handler.cache_dir / 'touch-device.json'
    if not binding and legacy.exists():
        try:
            path = _read_json_file(legacy, {}).get('path')
            if path:
                binding = {'device_path': path, 'device_name': _resolve_touch_name(path), 'target_display_indexes': [0], 'target_connectors': _display_connectors_for_indexes([0]), 'allow_joined_displays': False}
        except Exception:
            pass
    return binding or {'device_path': None, 'device_name': None, 'target_display_indexes': [0], 'target_connectors': _display_connectors_for_indexes([0]), 'allow_joined_displays': False}

def _validate_touch_device_path(dev_path: str | None) -> None:
    if dev_path is None:
        return
    if not isinstance(dev_path, str) or len(dev_path) > 256 or not dev_path.startswith('/dev/'):
        raise ValueError('touch device path is invalid')
    detected_paths = {
        device.get('path') for device in _nl_detect_touch_devices()
        if isinstance(device, dict) and isinstance(device.get('path'), str)
    }
    if dev_path not in detected_paths:
        raise ValueError('touch device path is not a detected touchscreen')


def _write_touch_binding(payload: dict) -> dict:
    cfg = _load_client_config()
    dev_path = payload.get('device_path') or payload.get('path')
    _validate_touch_device_path(dev_path)
    dev_name = _resolve_touch_name(dev_path)
    allow_joined = bool(payload.get('allow_joined_displays'))
    raw_indexes = payload.get('target_display_indexes') or payload.get('display_indexes') or payload.get('display_index') or [0]
    if not isinstance(raw_indexes, list):
        raw_indexes = [raw_indexes]
    indexes = []
    for v in raw_indexes:
        try:
            i = max(0, min(int(v), 3))
            if i not in indexes:
                indexes.append(i)
        except Exception:
            pass
    if not indexes:
        indexes = [0]
    if not allow_joined:
        indexes = indexes[:1]
    else:
        indexes = indexes[:2]
    binding = {
        'device_path': dev_path,
        'device_name': dev_name,
        'target_display_indexes': indexes,
        'target_connectors': _display_connectors_for_indexes(indexes),
        'allow_joined_displays': allow_joined,
        'updated_at': _iso_now(),
        'updated_by': payload.get('requested_by') or 'local-admin',
    }
    cfg['touch_binding'] = binding
    _write_client_config(cfg)
    if dev_path:
        _atomic_write_text(Handler.cache_dir / 'touch-device.json', json.dumps({'path': dev_path, 'name': dev_name}, indent=2))
    pending = Handler.cache_dir / 'pending-command.json'
    _ensure_real_directory(pending.parent, create=True)
    _atomic_write_text(pending, json.dumps({'action':'set_touch_binding','payload': binding,'requested_at':_iso_now(),'requested_by':'local-admin'}, indent=2))
    _safe_run(['systemctl', '--user', 'restart', 'screentra-client-heartbeat.service'], timeout=6)
    actor = _safe_run(['systemctl', '--user', 'start', 'screentra-client-actor.service'], timeout=6)
    return {'ok': True, 'touch_binding': binding, 'actor_start': actor}

def _service_state(name: str) -> dict:
    active = _safe_run(['systemctl', '--user', 'is-active', name], timeout=2)
    enabled = _safe_run(['systemctl', '--user', 'is-enabled', name], timeout=2)
    return {'name': name, 'active': (active['stdout'] or active['stderr']).strip(), 'enabled': (enabled['stdout'] or enabled['stderr']).strip(), 'active_ok': active['ok']}

def _system_service_state(name: str) -> dict:
    active = _safe_run(['sudo', '-n', 'systemctl', 'is-active', name], timeout=2)
    enabled = _safe_run(['sudo', '-n', 'systemctl', 'is-enabled', name], timeout=2)
    return {'name': name, 'active': (active['stdout'] or active['stderr']).strip(), 'enabled': (enabled['stdout'] or enabled['stderr']).strip(), 'active_ok': active['ok']}

def _sysfs_outputs() -> list[dict]:
    out = []
    root = Path('/sys/class/drm')
    try:
        for d in sorted(root.iterdir()):
            if '-' not in d.name:
                continue
            status = d / 'status'
            if not status.exists():
                continue
            state = _read_real_file(status, 64).decode('utf-8', errors='replace').strip()
            if state != 'connected':
                continue
            name = d.name.split('-', 1)[1]
            mode = None
            modes = d / 'modes'
            if modes.exists():
                first = (_read_real_file(modes, 4096).decode('utf-8', errors='replace').splitlines() or [''])[0]
                if 'x' in first:
                    try:
                        w, h = first.split('x', 1)[0], first.split('x', 1)[1].split()[0]
                        mode = {'width': int(w), 'height': int(h), 'source': 'sysfs'}
                    except Exception:
                        mode = {'label': first, 'source': 'sysfs'}
            out.append({'name': name, 'description': name, 'enabled': None, 'connected': True, 'position': {}, 'current_mode': mode, 'source': 'sysfs'})
            if len(out) >= MAX_DISPLAY_OUTPUTS:
                break
    except Exception:
        return []
    return out

def _wlr_outputs() -> list[dict]:
    env = {**os.environ, 'XDG_RUNTIME_DIR': os.environ.get('XDG_RUNTIME_DIR', f'/run/user/{os.getuid()}'), 'WAYLAND_DISPLAY': os.environ.get('WAYLAND_DISPLAY', 'wayland-0')}
    try:
        completed = _safe_run(['wlr-randr', '--json'], timeout=3, env=env)
        if completed.get('code') != 0:
            raise ValueError('wlr-randr failed')
        data = json.loads(
            _bound_text(completed.get('stdout') or '', MAX_JSON_FILE_BYTES),
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError('non-standard JSON constant')),
        )
        if not isinstance(data, list):
            raise ValueError('wlr-randr output is not a list')
        return [{'name': _bound_text(o.get('name'), 128), 'description': _bound_text(o.get('description'), 256), 'enabled': bool(o.get('enabled')), 'position': o.get('position') or {}, 'current_mode': next((m for m in o.get('modes', []) if m.get('current')), None)} for o in data[:MAX_DISPLAY_OUTPUTS] if isinstance(o, dict)]
    except Exception:
        return _sysfs_outputs()

def _read_tail(path: Path, max_bytes: int = 40000) -> str:
    try:
        data = _read_real_file(path, maximum=max(max_bytes, 4 * 1024 * 1024))
        return data.decode('utf-8', 'replace')[-max_bytes:]
    except Exception as e:
        return f'error reading {path}: {e}'

def _journal_tail(unit: str, lines: int = 160, system: bool = False) -> str:
    cmd = ['journalctl', '--no-pager', '-n', str(lines), '-u', unit]
    if system: cmd = ['sudo', '-n'] + cmd
    else: cmd.insert(1, '--user')
    r = _safe_run(cmd, timeout=6)
    return (r.get('stdout') or r.get('stderr') or '')[-40000:]

def _admin_logs(target: str) -> dict:
    install = Path.home() / '.local/share/screentra-client'
    state = Path.home() / '.local/state/screentra-client'
    cache = install / 'cache'
    targets = {
        'heartbeat': lambda: _journal_tail('screentra-client-heartbeat.service'),
        'actor': lambda: _journal_tail('screentra-client-actor.service'),
        'renderer0': lambda: _journal_tail('screentra-client-renderer@0.service'),
        'kiosk0': lambda: _journal_tail('screentra-cast-kiosk-kiosk@0.service', system=True),
        'launcher': lambda: _read_tail(state / 'kiosk-launcher.log'),
        'touch': lambda: _read_tail(Path('/tmp/ripley-touch-events.log')),
        'install': lambda: '\n\n'.join(_read_tail(p) for p in sorted(Path('/tmp').glob('player-client-*-install.log'))[-4:]),
        'heartbeat-cache': lambda: _read_tail(cache / 'last-heartbeat.json'),
    }
    if target == 'all': return {'target': target, 'logs': {k: fn() for k, fn in targets.items()}}
    fn = targets.get(target)
    if not fn: return {'target': target, 'error': 'unknown log target', 'valid_targets': sorted(targets)}
    return {'target': target, 'text': fn()}

def _ca_file() -> Path:
    env = os.environ.get('RIPLEY_CA_CERT')
    return Path(env) if env else Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt'

def _sha256_file(path: Path) -> str | None:
    try:
        return hashlib.sha256(_read_real_file(path, maximum=256 * 1024)).hexdigest()
    except Exception:
        return None

def _cert_info() -> dict:
    srv_path = Path.home() / '.local/share/screentra-client/server'
    try:
        server_url = _read_real_file(srv_path, 4096).decode('utf-8').strip().rstrip('/')
    except Exception:
        server_url = ''
    ca = _ca_file()
    try:
        ca_data = _read_real_file(ca, maximum=256 * 1024)
    except Exception:
        ca_data = b''
    ca_exists = bool(ca_data)
    verify = {'ok': False, 'error': 'server or CA missing'}
    parsed = urllib.parse.urlparse(server_url) if server_url else None
    if parsed and parsed.hostname and ca_exists:
        port = parsed.port or (443 if parsed.scheme == 'https' else 80)
        try:
            if parsed.scheme == 'https':
                ctx = ssl.create_default_context(cadata=ca_data.decode('utf-8'))
                with socket.create_connection((parsed.hostname, port), timeout=5) as sock:
                    with ctx.wrap_socket(sock, server_hostname=parsed.hostname) as ssock:
                        cert = ssock.getpeercert()
                verify = {'ok': True, 'host': parsed.hostname, 'port': port, 'subject': cert.get('subject'), 'issuer': cert.get('issuer'), 'not_after': cert.get('notAfter'), 'san': cert.get('subjectAltName')}
            else:
                verify = {'ok': True, 'warning': 'server URL is not HTTPS'}
        except Exception as e:
            verify = {'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES), 'host': parsed.hostname, 'port': port}
    return {'server_url': server_url, 'ca_path': str(ca), 'ca_exists': ca_exists, 'ca_size': len(ca_data), 'ca_sha256': _sha256_file(ca), 'verify': verify, 'published_ca_url': (server_url + '/install/screentra-cast-signage-ca.crt') if server_url else ''}

def _refresh_ca_from_server() -> dict:
    srv_path = Path.home() / '.local/share/screentra-client/server'
    try:
        server_url = _read_real_file(srv_path, 4096).decode('utf-8').strip().rstrip('/')
    except Exception:
        return {'ok': False, 'error': 'server file missing'}
    if not server_url: return {'ok': False, 'error': 'server URL empty'}
    url = server_url + '/install/screentra-cast-signage-ca.crt'; out = _ca_file()
    try:
        ca_path = _ca_file()
        ca_data = _read_real_file(ca_path, maximum=256 * 1024)
        ctx = _ssl.create_default_context(cadata=ca_data.decode('utf-8'))
        with _ur.urlopen(url, context=ctx, timeout=10) as response:
            data = response.read(256 * 1024 + 1)
        if len(data) > 256 * 1024:
            return {'ok': False, 'error': 'downloaded CA exceeds the client limit', 'url': url}
        if len(data) < 200 or b'BEGIN CERTIFICATE' not in data:
            return {'ok': False, 'error': f'downloaded CA did not look like a certificate ({len(data)} bytes)', 'url': url}
        _ensure_real_directory(out.parent, create=True)
        _atomic_write_text(out, data.decode('utf-8'), mode=0o644)
        verify = _cert_info().get('verify')
        restart = _safe_run(['systemctl', '--user', 'restart', 'screentra-client-heartbeat.service', 'screentra-client-actor.service'], timeout=8)
        return {'ok': True, 'url': url, 'ca_path': str(out), 'bytes': len(data), 'sha256': _sha256_file(out), 'verify': verify, 'restart': restart}
    except Exception as e:
        return {'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES), 'url': url}



def _read_proc_stat_cpu() -> tuple[int, int] | None:
    try:
        parts = _read_bounded_path(Path('/proc/stat'), MAX_SYSTEM_METRICS_BYTES).splitlines()[0].split()[1:]
        vals = [int(x) for x in parts]
        idle = vals[3] + (vals[4] if len(vals) > 4 else 0)
        total = sum(vals)
        return total, idle
    except Exception:
        return None

def _cpu_usage_percent(sample_secs: float = 0.12) -> float | None:
    a = _read_proc_stat_cpu()
    if not a:
        return None
    time.sleep(sample_secs)
    b = _read_proc_stat_cpu()
    if not b:
        return None
    total_delta = b[0] - a[0]
    idle_delta = b[1] - a[1]
    if total_delta <= 0:
        return None
    return round(max(0.0, min(100.0, (1.0 - (idle_delta / total_delta)) * 100.0)), 1)

def _cpu_temp_c() -> float | None:
    candidates = []
    try:
        for z in Path('/sys/class/thermal').glob('thermal_zone*/temp'):
            typ = _read_bounded_path(z.parent.joinpath('type'), 256).strip().lower() if z.parent.joinpath('type').exists() else ''
            score = 0 if any(k in typ for k in ('cpu', 'x86_pkg_temp', 'k10temp', 'tctl', 'soc')) else 1
            candidates.append((score, z))
    except Exception:
        pass
    try:
        for z in Path('/sys/class/hwmon').glob('hwmon*/temp*_input'):
            label = ''
            label_path = z.with_name(z.name.replace('_input', '_label'))
            if label_path.exists():
                label = _read_bounded_path(label_path, 256).strip().lower()
            score = 0 if any(k in label for k in ('cpu', 'tctl', 'tdie', 'package', 'soc')) else 2
            candidates.append((score, z))
    except Exception:
        pass
    for _, path in sorted(candidates, key=lambda x: x[0]):
        try:
            raw = int(_read_bounded_path(path, 128).strip())
            c = raw / 1000.0 if raw > 1000 else float(raw)
            if -20.0 < c < 130.0:
                return round(c, 1)
        except Exception:
            continue
    return None

def _ram_usage() -> dict:
    info = {}
    try:
        for line in _read_bounded_path(Path('/proc/meminfo'), MAX_SYSTEM_METRICS_BYTES).splitlines():
            k, v = line.split(':', 1)
            info[k] = int(v.strip().split()[0]) * 1024
        total = info.get('MemTotal') or 0
        avail = info.get('MemAvailable') or 0
        used = max(0, total - avail)
        pct = round((used / total) * 100.0, 1) if total else None
        return {'total_bytes': total, 'used_bytes': used, 'available_bytes': avail, 'percent': pct}
    except Exception as e:
        return {'error': _bound_text(str(e), MAX_ERROR_BYTES)}

def _gpu_usage() -> dict:
    helper_dir = Path.home() / '.local/share/screentra-client'
    helper = next((p for p in (helper_dir / 'screentra-gpu-health.py', helper_dir / 'ripley-gpu-health.py') if p.exists()), helper_dir / 'screentra-gpu-health.py')
    if helper.exists():
        try:
            r = _sp.run([sys.executable, str(helper)], stdout=_sp.PIPE, stderr=_sp.PIPE, text=True, timeout=4, check=False)
            helper_stdout = _bound_text(r.stdout or '', MAX_GPU_HELPER_OUTPUT_BYTES)
            helper_stderr = _bound_text(r.stderr or '', MAX_GPU_HELPER_OUTPUT_BYTES)
            if helper_stdout.strip():
                data = json.loads(
                    helper_stdout.strip().splitlines()[-1],
                    parse_constant=lambda _: (_ for _ in ()).throw(ValueError('non-standard JSON constant')),
                )
                if helper_stderr.strip():
                    data.setdefault('stderr', helper_stderr.strip()[-500:])
                return data
            if helper_stderr.strip():
                return {'percent': None, 'device': None, 'source': str(helper), 'error': helper_stderr.strip()[-500:]}
        except Exception as e:
            return {'percent': None, 'device': None, 'source': str(helper), 'error': _bound_text(str(e), MAX_ERROR_BYTES)}
    # Fallback for partial/upgrading installs: generic DRM busy percent.
    out = {'percent': None, 'device': None, 'source': None, 'available': False, 'health': 'unknown', 'health_notes': ['GPU helper not installed yet']}
    try:
        for busy in sorted(Path('/sys/class/drm').glob('card*/device/gpu_busy_percent')):
            raw = _read_bounded_path(busy, 128).strip()
            out.update({'percent': float(raw), 'device': busy.parent.parent.name, 'source': str(busy), 'available': True, 'method': 'drm-gpu_busy_percent', 'health': 'ok'})
            return out
    except Exception as e:
        out['error'] = _bound_text(str(e), MAX_ERROR_BYTES)
    return out

def _system_metrics() -> dict:
    load = None
    try:
        load = os.getloadavg()
    except Exception:
        pass
    return {
        'cpu': {'percent': _cpu_usage_percent(), 'temp_c': _cpu_temp_c(), 'loadavg': load},
        'ram': _ram_usage(),
        'gpu': _gpu_usage(),
    }

def _client_backup_root() -> Path:
    p = Handler.cache_dir.parent / 'backups'
    _ensure_real_directory(p, create=True)
    return p

def _safe_tar_add(tar, path: Path, arcname: str, *, exclude_state: bool = True) -> int:
    """Add path to tar while excluding local identity/state/secrets.

    This is a software/config-shape backup, not a client clone. It intentionally
    skips cache/layouts, client_id, server URL, CA/certs/keys, auth sessions, and
    previously generated backups, and Chromium profiles so restoring it cannot impersonate the old box
    or overwrite target-server trust material.
    """
    added = 0
    deny_names = {'cache', 'admin-auth', 'backups', 'client-id', 'server', 'config.json'}
    deny_suffixes = ('.crt', '.key', '.pem', '.p12', '.pfx')
    try:
        if not path.exists():
            return 0
        if path.is_file():
            if exclude_state and (path.name in deny_names or path.name.endswith(deny_suffixes)):
                return 0
            tar.add(path, arcname=arcname, recursive=False)
            return 1
        for child in sorted(path.rglob('*')):
            rel = child.relative_to(path)
            parts = set(rel.parts)
            if exclude_state and (parts & deny_names):
                continue
            if exclude_state and any(str(part).startswith('chromium-profile') for part in rel.parts):
                continue
            if exclude_state and child.name.endswith(deny_suffixes):
                continue
            if child.is_file() or child.is_symlink():
                tar.add(child, arcname=str(Path(arcname) / rel), recursive=False)
                added += 1
    except Exception:
        return added
    return added

def _create_client_software_backup() -> dict:
    root = _client_backup_root()
    ts = _dt.now(_tz.utc).strftime('%Y%m%dT%H%M%SZ')
    host = socket.gethostname().replace('/', '-').replace(' ', '-')
    name = f'screentra-client-software-{host}-{ts}.tar.gz'
    out = root / name
    install = Path.home() / '.local/share/screentra-client'
    bindir = Path.home() / '.local/bin'
    user_units = Path.home() / '.config/systemd/user'
    manifest = {
        'created_at': _iso_now(),
        'hostname': socket.gethostname(),
        'kind': 'screentra-client-software-backup',
        'excluded_state': ['cache/', 'admin-auth/', 'backups/', 'chromium-profile*/', 'client-id', 'server', 'config.json', '*.crt', '*.key', '*.pem', '*.p12', '*.pfx'],
        'paths': [],
    }
    try:
        with tarfile.open(out, 'w:gz') as tar:
            n = _safe_tar_add(tar, install, 'screentra-client', exclude_state=True)
            manifest['paths'].append({'source': str(install), 'archive': 'screentra-client', 'files': n})
            helper_count = 0
            for helper in sorted(bindir.glob('ripley-*')):
                helper_count += _safe_tar_add(tar, helper, str(Path('local-bin') / helper.name), exclude_state=True)
            manifest['paths'].append({'source': str(bindir / 'ripley-*'), 'archive': 'local-bin/', 'files': helper_count})
            unit_count = 0
            for unit in sorted(user_units.glob('ripley-*.service')):
                unit_count += _safe_tar_add(tar, unit, str(Path('systemd-user') / unit.name), exclude_state=True)
            manifest['paths'].append({'source': str(user_units / 'ripley-*.service'), 'archive': 'systemd-user/', 'files': unit_count})
            for sys_unit in [Path('/etc/systemd/system/screentra-cast-kiosk-kiosk@.service')]:
                if sys_unit.exists():
                    manifest['paths'].append({'source': str(sys_unit), 'archive': str(Path('systemd-system') / sys_unit.name), 'files': _safe_tar_add(tar, sys_unit, str(Path('systemd-system') / sys_unit.name), exclude_state=True)})
            info = tarfile.TarInfo('MANIFEST.json')
            data = json.dumps(manifest, indent=2).encode()
            info.size = len(data)
            info.mtime = int(time.time())
            tar.addfile(info, fileobj=__import__('io').BytesIO(data))
        return {'ok': True, 'filename': name, 'path': str(out), 'bytes': out.stat().st_size, 'download_url': '/api/admin/client-backup/download?file=' + urllib.parse.quote(name), 'manifest': manifest}
    except Exception as e:
        try:
            if out.exists(): out.unlink()
        except Exception:
            pass
        return {'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES)}

def _reboot_device(confirm: bool = False) -> dict:
    """Schedule a device reboot after the HTTP response is sent.

    This endpoint is only reachable through the authenticated local admin port.
    Use sudo -n so a missing passwordless reboot rule fails immediately instead
    of hanging the renderer on a password prompt.
    """
    if not confirm:
        return {'ok': False, 'error': 'confirmation required'}
    def _run_reboot():
        try:
            _sp.Popen(['sudo', '-n', 'systemctl', 'reboot'], stdout=_sp.DEVNULL, stderr=_sp.DEVNULL)
        except Exception:
            pass
    # Quick permission probe that does not reboot.
    probe = _safe_run(['sudo', '-n', 'systemctl', '--help'], timeout=3)
    if not probe.get('ok'):
        return {'ok': False, 'error': 'sudo -n systemctl is not available for this user', 'probe': probe}
    threading.Timer(2.0, _run_reboot).start()
    return {'ok': True, 'scheduled': True, 'delay_seconds': 2, 'message': 'Device reboot scheduled.'}

def _admin_status() -> dict:
    base = _nl_status(); cache = Handler.cache_dir; install = cache.parent
    pending = install / 'pending-command.json'; result = cache / 'command-result.json'
    chromium = _safe_run(['pgrep', '-af', 'chromium.*127.0.0.1:390'], timeout=2)
    labwc = _safe_run(['pgrep', '-af', '^labwc'], timeout=2)
    services = [_system_service_state('screentra-client-heartbeat.service'), _system_service_state('screentra-client-actor.service'), _system_service_state('screentra-client-admin.service'), _system_service_state('screentra-cast-kiosk@0.service'), _system_service_state('screentra-cast-kiosk@1.service')]
    for svc in services:
        if svc.get('name') == 'screentra-client-actor.service' and svc.get('active') == 'inactive' and svc.get('enabled') == 'enabled':
            svc['active'] = 'ready'
            svc['active_ok'] = True
            svc['note'] = 'one-shot command actor; inactive means no pending command'
        if svc.get('name') == 'screentra-cast-kiosk-kiosk@1.service' and svc.get('active') == 'inactive' and svc.get('enabled') == 'disabled':
            svc['active'] = 'disabled'
            svc['active_ok'] = True
            svc['note'] = 'secondary kiosk output intentionally disabled while touchscreen-only mode is active'
    calibration = _read_json_file(cache / 'touch-calibration.json', [])
    pending_state = _read_json_file(pending, None)
    result_state = _read_json_file(result, None)
    return {'status': base, 'time': _iso_now(), 'uptime_seconds': time.monotonic(), 'auth': _auth_source(), 'metrics': _system_metrics(), 'display_governance': _load_display_governance(), 'services': services, 'processes': {'chromium': chromium.get('stdout', ''), 'labwc': labwc.get('stdout', '')}, 'outputs': _wlr_outputs(), 'touch': {'devices': _nl_detect_touch_devices(), 'binding': _current_touch_binding(), 'calibration': calibration}, 'ca': _cert_info(), 'command_state': {'pending_command': pending_state, 'last_result': result_state}}


# === local admin auth =========================================================

def _auth_dir() -> Path:
    p = Handler.cache_dir.parent / 'admin-auth'
    _ensure_real_directory(p, create=True)
    return p

def _auth_secret() -> bytes:
    p = _auth_dir() / 'session-secret'
    try:
        return _read_real_file(p, maximum=4096).strip()
    except FileNotFoundError:
        _atomic_write_text(p, secrets.token_urlsafe(32), mode=0o600)
        return _read_real_file(p, maximum=4096).strip()

def _password_hash(password: str, salt: str | None = None) -> str:
    salt = salt or secrets.token_hex(16)
    dk = hashlib.pbkdf2_hmac('sha256', password.encode(), salt.encode(), 120000)
    return 'pbkdf2_sha256$120000$' + salt + '$' + base64.b64encode(dk).decode()

def _verify_password(password: str, encoded: str) -> bool:
    try:
        if encoded.startswith('sha256:'):
            _prefix, salt, expected = encoded.split(':', 2)
            h = hashlib.sha256()
            h.update(salt.encode()); h.update(b':'); h.update(password.encode())
            return hmac.compare_digest(h.hexdigest(), expected)
        algo, rounds, salt, digest = encoded.split('$', 3)
        if algo != 'pbkdf2_sha256': return False
        dk = hashlib.pbkdf2_hmac('sha256', password.encode(), salt.encode(), int(rounds))
        return hmac.compare_digest(base64.b64encode(dk).decode(), digest)
    except Exception:
        return False

def _synced_users_path() -> Path:
    return Handler.cache_dir.parent / 'admin-users.json'

def _load_admin_users() -> list[dict]:
    path = _synced_users_path()
    if path.exists():
        try:
            data = _read_json_file(path, {})
            users = data.get('users') if isinstance(data, dict) else data
            if isinstance(users, list):
                return [u for u in users if isinstance(u, dict) and u.get('username') and (u.get('password_hash') or u.get('password'))]
        except Exception:
            pass
    return []

def _auth_source() -> dict:
    users = _load_admin_users()
    if users:
        try: synced_at = _read_json_file(_synced_users_path(), {}).get('synced_at')
        except Exception: synced_at = None
        return {'source': 'synced_server_users', 'fallback_default': False, 'user_count': len(users), 'synced_at': synced_at}
    return {'source': 'unprovisioned', 'fallback_default': False, 'user_count': 0, 'warning': 'No local admin users are provisioned; sync an operator account from the managed server.'}

def _check_login(username: str, password: str) -> tuple[bool, dict]:
    users = _load_admin_users()
    if users:
        for u in users:
            if hmac.compare_digest(str(u.get('username')), username):
                ph = u.get('password_hash')
                if ph and _verify_password(password, ph):
                    return True, {'username': username, 'source': 'synced_server_users'}
                if u.get('password') and hmac.compare_digest(str(u.get('password')), password):
                    return True, {'username': username, 'source': 'synced_server_users'}
        return False, {'error': 'invalid username or password', **_auth_source()}
    return False, {'error': 'local admin authentication is not provisioned', **_auth_source()}

def _make_session(username: str, source: str) -> str:
    exp = int(time.time()) + 12 * 3600
    nonce = secrets.token_urlsafe(12)
    body = f'{username}|{source}|{exp}|{nonce}'
    sig = hmac.new(_auth_secret(), body.encode(), hashlib.sha256).hexdigest()
    return base64.urlsafe_b64encode((body + '|' + sig).encode()).decode()

def _parse_cookie(header: str, name: str) -> str | None:
    for part in (header or '').split(';'):
        if '=' in part:
            k, v = part.strip().split('=', 1)
            if k == name: return v
    return None

def _session_user(cookie_header: str) -> dict | None:
    tok = _parse_cookie(cookie_header, 'ripley_admin_session')
    if not tok: return None
    try:
        raw = base64.urlsafe_b64decode(tok.encode()).decode()
        username, source, exp, nonce, sig = raw.rsplit('|', 4)
        body = f'{username}|{source}|{exp}|{nonce}'
        good = hmac.new(_auth_secret(), body.encode(), hashlib.sha256).hexdigest()
        if not hmac.compare_digest(sig, good): return None
        if int(exp) < int(time.time()): return None
        return {'username': username, 'source': source, 'expires_at': int(exp)}
    except Exception:
        return None

def _admin_login_html() -> str:
    src = _auth_source()
    warn = 'No local admin account is provisioned yet; sync an operator account from the managed server.' if not src.get('user_count') else 'Using synced server users.'
    return '<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Screentra Cast Admin Sign In</title><style>body{margin:0;background:#07111f;color:#e5eefc;font-family:system-ui,-apple-system,Segoe UI,sans-serif;display:grid;place-items:center;min-height:100vh}.card{width:min(430px,92vw);background:#0f172a;border:1px solid #243247;border-radius:18px;padding:24px;box-shadow:0 20px 70px rgba(0,0,0,.4)}h1{margin:0 0 8px}.muted{color:#91a4bf}.warn{border:1px solid rgba(245,158,11,.45);background:rgba(245,158,11,.08);border-radius:12px;padding:10px;margin:14px 0;color:#facc15}label{display:block;margin-top:12px;color:#91a4bf;font-size:12px;text-transform:uppercase;letter-spacing:.08em}input{width:100%;margin-top:6px;padding:12px;border-radius:10px;border:1px solid #243247;background:#07111f;color:#e5eefc;font-size:16px}button{width:100%;margin-top:16px;padding:12px;border:0;border-radius:999px;background:#38bdf8;color:#03131f;font-weight:900;font-size:15px}.err{color:#fca5a5;min-height:20px;margin-top:10px}</style></head><body><form class="card" id="f"><h1>Screentra Cast Admin</h1><div class="muted">Sign in to manage this local player.</div><div class="warn">'+warn+'</div><label>Username</label><input id="u" autocomplete="username" value="admin"><label>Password</label><input id="p" type="password" autocomplete="current-password" autofocus><button>Sign in</button><div class="err" id="e"></div></form><script>async function readJsonBounded(r,max=65536){const reader=r.body&&r.body.getReader?r.body.getReader():null;if(!reader)throw new Error("response body unavailable");const decoder=new TextDecoder();let total=0,text="";try{while(true){const p=await reader.read();if(p.done){text+=decoder.decode();return JSON.parse(text)}const v=p.value||new Uint8Array();total+=v.byteLength;if(total>max){try{await reader.cancel()}catch(_e){}throw new Error("response exceeds its size limit")}text+=decoder.decode(v,{stream:true})}}finally{reader.releaseLock()}}document.getElementById("f").addEventListener("submit",async ev=>{ev.preventDefault();e.textContent="Signing in…";try{const r=await fetch("/api/admin/auth/login",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({username:u.value,password:p.value})});const j=await readJsonBounded(r);if(r.ok&&j.ok){location.href="/"}else{e.textContent=j.error||"Login failed"}}catch(x){e.textContent=String(x)}});</script></body></html>'

def _admin_auth_payload(handler) -> dict:
    user = _session_user(handler.headers.get('Cookie', ''))
    return {'authenticated': bool(user), 'user': user, **_auth_source()}

def _csrf_allows_mutation(headers) -> bool:
    """Allow same-origin browser mutations; tolerate headerless local clients."""
    source = headers.get('Origin') or headers.get('Referer')
    if not source:
        return True
    try:
        parsed = urllib.parse.urlparse(source)
        host = str(headers.get('Host') or '').strip().lower()
        if not host or parsed.scheme != 'http' or parsed.netloc.lower() != host:
            return False
        return True
    except Exception:
        return False


def _admin_requires_auth(path: str) -> bool:
    if os.environ.get('RIPLEY_ADMIN_MODE', '').lower() not in ('1', 'true', 'yes'):
        return False
    if path in ('/api/admin/auth/login', '/api/admin/auth/status', '/login', '/login.html'):
        return False
    if path.startswith('/api/admin') or path in ('/', '/admin.html'):
        return True
    return False

def _mutation_requires_auth(path: str) -> bool:
    if path in ('/api/admin/auth/login', '/api/admin/auth/logout', '/api/admin/auth/status'):
        return False
    return path in ('/api/touchscreen/select', '/api/touch-calibration.json', '/api/client-config.json') or path.startswith('/api/admin/')

ADMIN_HTML = """<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Screentra Cast Player Admin</title><style>
:root{--bg:#07111f;--panel:#0f172a;--panel2:#111c31;--line:#26364f;--text:#e5eefc;--muted:#91a4bf;--ok:#22c55e;--warn:#f59e0b;--err:#ef4444;--accent:#38bdf8;--violet:#a78bfa}*{box-sizing:border-box}body{margin:0;background:radial-gradient(circle at top left,rgba(56,189,248,.14),transparent 34rem),linear-gradient(160deg,#07111f,#020617);color:var(--text);font:14px/1.45 system-ui,-apple-system,Segoe UI,sans-serif}.wrap{max-width:1380px;margin:0 auto;padding:24px}.top{display:flex;gap:16px;align-items:flex-start;justify-content:space-between;margin-bottom:18px}.title h1{margin:0;font-size:30px;letter-spacing:-.03em}.title p{margin:6px 0 0;color:var(--muted)}.pill{display:inline-flex;align-items:center;gap:6px;padding:5px 10px;border-radius:999px;border:1px solid var(--line);font-weight:900;font-size:12px;text-transform:uppercase;letter-spacing:.08em}.ok{color:var(--ok);border-color:rgba(34,197,94,.5)}.ready{color:#7dd3fc;border-color:rgba(125,211,252,.62);background:rgba(14,116,144,.12)}.disabled{color:#cbd5e1;border-color:rgba(203,213,225,.38);background:rgba(148,163,184,.10)}.warn{color:var(--warn);border-color:rgba(245,158,11,.5)}.err{color:var(--err);border-color:rgba(239,68,68,.5)}.muted{color:var(--muted)}.small{color:var(--muted);font-size:12px}.cards{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:12px;margin:14px 0 18px}.metric{background:linear-gradient(180deg,rgba(17,28,49,.96),rgba(15,23,42,.9));border:1px solid var(--line);border-radius:18px;padding:16px;box-shadow:0 14px 44px rgba(0,0,0,.24)}.metric .label{color:var(--muted);font-size:12px;text-transform:uppercase;letter-spacing:.08em}.metric .value{font-size:28px;font-weight:950;margin-top:7px;letter-spacing:-.04em}.metric .sub{color:var(--muted);margin-top:4px;min-height:20px}.bar{height:8px;background:#07111f;border-radius:999px;overflow:hidden;border:1px solid rgba(148,163,184,.18);margin-top:12px}.fill{height:100%;background:linear-gradient(90deg,var(--accent),var(--violet));width:0%}.sections{display:grid;gap:12px}.section,.panelcard{background:rgba(15,23,42,.9);border:1px solid var(--line);border-radius:16px;overflow:hidden;box-shadow:0 12px 38px rgba(0,0,0,.22)}.panelcard{padding:16px 18px 18px}.panelcard h2{margin:0 0 12px;font-size:16px}.fixed-panels{margin:14px 0 12px}details.section>summary{list-style:none;cursor:pointer;display:flex;align-items:center;justify-content:space-between;gap:12px;padding:16px 18px;font-weight:950;font-size:16px}details.section>summary::-webkit-details-marker{display:none}.chev{color:var(--muted);font-size:18px;transition:transform .16s ease}details[open] .chev{transform:rotate(90deg)}.body{border-top:1px solid var(--line);padding:16px 18px 18px;background:rgba(2,6,23,.16)}.kv{display:grid;grid-template-columns:170px 1fr;gap:8px 12px}.k{color:var(--muted);font-size:12px;text-transform:uppercase;letter-spacing:.06em}.v{word-break:break-word}.actions{display:flex;gap:8px;flex-wrap:wrap;margin-top:12px;align-items:center}button,select,a.btn{background:#17243a;color:var(--text);border:1px solid var(--line);border-radius:10px;padding:9px 11px;font-weight:800;text-decoration:none;cursor:pointer}button:hover,a.btn:hover,select:hover{border-color:var(--accent)}button.danger{background:rgba(127,29,29,.72);border-color:rgba(239,68,68,.65);color:#fecaca}.split{display:grid;grid-template-columns:1fr 1fr;gap:14px}.service{display:flex;align-items:center;justify-content:space-between;gap:12px;border-bottom:1px solid rgba(148,163,184,.12);padding:10px 0}.service:last-child{border-bottom:0}pre{margin:0;white-space:pre-wrap;word-break:break-word;max-height:420px;overflow:auto;background:#050b14;border:1px solid #182338;border-radius:10px;padding:12px;color:#cbd5e1}.logbar{display:flex;gap:8px;margin-bottom:10px;flex-wrap:wrap}.statusline{margin-top:10px;color:var(--muted)}label{display:inline-flex;gap:7px;align-items:center;color:var(--muted)}input[type=checkbox]{accent-color:var(--accent)}@media(max-width:1000px){.cards{grid-template-columns:repeat(2,minmax(0,1fr))}.split{grid-template-columns:1fr}}@media(max-width:640px){.wrap{padding:14px}.top{display:block}.cards{grid-template-columns:1fr}.kv{grid-template-columns:1fr}.actions{align-items:stretch}.actions>*{width:100%;justify-content:center}}
</style></head><body><div class="wrap"><div class="top"><div class="title"><h1>Screentra Cast Player Admin</h1><p>Easy setup / diagnostics for this local signage player. No layout editor here.</p></div><div id="overall" class="pill warn">LOADING</div></div>
<div class="cards"><section class="metric"><div class="label">CPU</div><div id="cpuValue" class="value">—</div><div id="cpuSub" class="sub">Temp —</div><div class="bar"><div id="cpuBar" class="fill"></div></div></section><section class="metric"><div class="label">RAM</div><div id="ramValue" class="value">—</div><div id="ramSub" class="sub">—</div><div class="bar"><div id="ramBar" class="fill"></div></div></section><section class="metric"><div class="label">GPU</div><div id="gpuValue" class="value">—</div><div id="gpuSub" class="sub">—</div><div class="bar"><div id="gpuBar" class="fill"></div></div></section></div>
<div class="sections">
<div class="split fixed-panels"><section class="panelcard"><h2>Device online / working</h2><div id="device" class="kv"></div><div class="actions"><button onclick="refreshAll()">Refresh</button><a class="btn" href="/">Open player</a><a class="btn" href="/touch-calibration.html">Touch calibration</a></div><div id="deviceMsg" class="statusline"></div></section><section class="panelcard"><h2>Services</h2><div id="services"></div><div class="actions"><button onclick="restartCore()">Restart heartbeat + actor</button><button class="danger" onclick="rebootDevice()">Reboot device</button></div></section></div>
<details class="section"><summary><span>Backup</span><span class="chev">›</span></summary><div class="body"><div class="kv"><div class="k">Client software backup</div><div class="v">Creates a portable software/config-shape archive for this player. It excludes client identity, server URL, config.json, CA/certs/keys, cached layouts, admin sessions, Chromium profiles, and previous backups.</div><div class="k">Update recommendation</div><div class="v">For client software updates, use the server-served installer/update_client path unless the client cannot reach the server. A separate upload-style update file would need package signing, CA preservation, rollback, and offline restore rules.</div></div><div class="actions"><button onclick="backupClient()">Create client backup</button></div><div id="backupMsg" class="statusline"></div></div></details>
<details class="section"><summary><span>Certificate / CA</span><span class="chev">›</span></summary><div class="body"><div id="ca" class="kv"></div><div class="actions"><button onclick="refreshCa()">Refresh CA from server</button><button onclick="loadCerts()">Re-check cert</button></div><div id="caMsg" class="statusline"></div></div></details>
<details class="section"><summary><span>Displays / touch</span><span class="chev">›</span></summary><div class="body"><div class="split"><div><h3>Displays</h3><div id="displays" class="kv"></div><div class="actions"><label>Active displays <select id="displayCount"><option value="1">1</option><option value="2">2</option><option value="3">3</option><option value="4">4</option></select></label><button onclick="saveDisplayCount()">Apply display count</button></div></div><div><h3>Touch binding</h3><div id="touchSummary" class="kv"></div><div class="actions"><label>Touch device <select id="touchDevice"></select></label><label>Bind to display <select id="touchDisplayA"></select></label><label><input id="touchJoined" type="checkbox" onchange="toggleTouchJoined()"> allow joined/tiled two-display touch surface</label><label id="touchDisplayBWrap" style="display:none">Second display <select id="touchDisplayB"></select></label><button onclick="saveTouchBinding()">Apply touch binding</button></div></div></div><div id="displayMsg" class="statusline"></div></div></details>
<details class="section"><summary><span>Logs</span><span class="chev">›</span></summary><div class="body"><div class="logbar"><select id="logTarget"><option value="heartbeat">heartbeat</option><option value="actor">actor</option><option value="renderer0">renderer0</option><option value="kiosk0">labwc kiosk</option><option value="launcher">launcher</option><option value="touch">touch</option><option value="install">install</option><option value="heartbeat-cache">heartbeat cache</option><option value="all">all</option></select><button onclick="loadLogs()">Load logs</button></div><pre id="logs">Select a log target.</pre></div></details>
</div></div><script>
const $=id=>document.getElementById(id); const esc=s=>String(s??'').replace(/[&<>\"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','\"':'&quot;',"'":'&#39;'}[c]));
function kv(keys){return keys.map(([k,v])=>`<div class="k">${esc(k)}</div><div class="v">${esc(v??'—')}</div>`).join('')} function pill(ok,txt,cls){return `<span class="pill ${cls|| (ok?'ok':'err')}">${esc(txt)}</span>`} function servicePill(x){const active=String(x.active||'unknown').toLowerCase(); const enabled=String(x.enabled||'').toLowerCase(); if(active==='ready')return pill(true,'READY','ready'); if(active==='disabled'||enabled==='disabled')return pill(true,'DISABLED','disabled'); return pill(!!x.active_ok,x.active||'unknown');}
function pct(v){v=Number(v); return Number.isFinite(v)?Math.max(0,Math.min(100,v)):0} function fmtPct(v){return Number.isFinite(Number(v))?Number(v).toFixed(1)+'%':'—'} function bytes(n){n=Number(n); if(!Number.isFinite(n)||n<=0)return '—'; const u=['B','KB','MB','GB','TB']; let i=0; while(n>=1024&&i<u.length-1){n/=1024;i++} return n.toFixed(i?1:0)+' '+u[i]}
async function readTextBounded(response,maximum){const reader=response.body&&response.body.getReader?response.body.getReader():null;if(!reader)throw new Error('response body is unavailable');const decoder=new TextDecoder();let total=0,text='';try{while(true){const part=await reader.read();if(part.done){text+=decoder.decode();return text;}const value=part.value||new Uint8Array();total+=value.byteLength;if(total>maximum){try{await reader.cancel();}catch(_e){}throw new Error('response exceeds its size limit');}text+=decoder.decode(value,{stream:true});}}finally{reader.releaseLock();}}
async function api(path,opts){const r=await fetch(path,{cache:'no-store',...(opts||{})}); const t=await readTextBounded(r,64*1024); try{return JSON.parse(t)}catch{return {raw:t,status:r.status}}}
async function refreshAll(){const d=await api('/api/admin/status'); renderStatus(d)}
function renderCards(d){const m=d.metrics||{}, cpu=m.cpu||{}, ram=m.ram||{}, gpu=m.gpu||{}, s=d.status||{}; $('cpuValue').textContent=fmtPct(cpu.percent); $('cpuSub').textContent='Temp '+(cpu.temp_c!=null?cpu.temp_c+' °C':'—')+(cpu.loadavg?` · load ${Number(cpu.loadavg[0]).toFixed(2)}`:''); $('cpuBar').style.width=pct(cpu.percent)+'%'; $('ramValue').textContent=fmtPct(ram.percent); $('ramSub').textContent=`${bytes(ram.used_bytes)} / ${bytes(ram.total_bytes)}`; $('ramBar').style.width=pct(ram.percent)+'%'; $('gpuValue').textContent=gpu.percent!=null?fmtPct(gpu.percent):(gpu.temp_c!=null?gpu.temp_c+' °C':'—'); const gpuNotes=(gpu.health_notes||[]).join(' · '); $('gpuSub').textContent=(gpu.device||gpu.vendor||'GPU')+(gpu.health?` · ${gpu.health}`:'')+(gpu.percent==null?' · usage n/a':'')+(gpu.frequency_mhz!=null?` · ${gpu.frequency_mhz} MHz`:'')+(gpu.vram_percent!=null?` · VRAM ${fmtPct(gpu.vram_percent)}`:'')+(gpuNotes?` · ${gpuNotes}`:''); $('gpuBar').style.width=pct(gpu.percent)+'%';}
function renderStatus(d){const s=d.status||{}; $('overall').className='pill '+(s.connection==='online'?'ok':'err'); $('overall').textContent=s.connection==='online'?'ONLINE':'CHECK'; renderCards(d); $('device').innerHTML=kv([['Hostname',s.hostname],['LAN admin URL',s.admin_url],['Client ID',s.client_id],['Server',s.server_url],['Connection',s.connection],['Last seen',s.last_seen],['Display',`${s.display_label||'—'} · ${s.display_resolution||'—'} · idx ${s.display_index}`],['Layout',s.assigned_layout_id||'No layout assigned'],['Touch',s.touch_device||'not detected']]); const ca=d.ca||{}; $('ca').innerHTML=kv([['CA path',ca.ca_path],['CA SHA256',ca.ca_sha256],['Published CA',ca.published_ca_url],['Verify',ca.verify?.ok?'OK':(ca.verify?.error||'failed')],['Server cert expires',ca.verify?.not_after]]); $('services').innerHTML=(d.services||[]).map(x=>`<div class="service"><div><b>${esc(x.name)}</b><div class="small">enabled: ${esc(x.enabled)}${x.note?' · '+esc(x.note):''}</div></div>${servicePill(x)}</div>`).join(''); const g=d.display_governance||{}; const dc=$('displayCount'); if(dc) dc.value=String(g.active_max_displays||1); renderTouchControls(d); const tb=d.touch?.binding||{}; $('displays').innerHTML=kv([['Active display count',`${g.active_max_displays||1} / detected ${g.installer_detected_max_displays||1}`],['Outputs',(d.outputs||[]).map(o=>`${o.name}:${o.enabled===true?'on':(o.enabled===false?'off':'connected')} ${o.current_mode?(o.current_mode.width?o.current_mode.width+'x'+o.current_mode.height:(o.current_mode.label||'')):''}`).join(' | ')||'—'],['Calibration runs',(d.touch?.calibration||[]).length]]); $('touchSummary').innerHTML=kv([['Touch devices',(d.touch?.devices||[]).map(t=>`${t.name} ${t.path} ${t.reason||''}`).join(' | ')||'—'],['Touch binding',tb.device_name?`${tb.device_name} → ${(tb.target_connectors||tb.target_display_indexes||[]).join(', ')||'all active outputs'}${tb.allow_joined_displays?' (joined/tiled span)':''}`:'not set']]);}
async function loadCerts(){const c=await api('/api/admin/certificates'); $('ca').innerHTML=kv([['CA path',c.ca_path],['CA SHA256',c.ca_sha256],['Published CA',c.published_ca_url],['Verify',c.verify?.ok?'OK':(c.verify?.error||'failed')],['Server cert expires',c.verify?.not_after]]);}
async function refreshCa(){if(!confirm('Refresh the local CA from the saved server URL and restart heartbeat/actor?')) return; $('caMsg').textContent='Refreshing CA…'; const r=await api('/api/admin/ca/refresh',{method:'POST'}); $('caMsg').textContent=r.ok?'CA refreshed and services restarted.':('CA refresh failed: '+(r.error||JSON.stringify(r))); await loadCerts();}
async function restartCore(){if(!confirm('Restart heartbeat and actor services?'))return; const r=await api('/api/admin/services/restart',{method:'POST'}); alert(r.ok?'Restart requested.':'Restart failed: '+(r.error||JSON.stringify(r))); await refreshAll();}
async function rebootDevice(){if(!confirm('Reboot this player device now? The screen will go offline while it restarts.'))return; if(!confirm('Final confirmation: reboot the device?'))return; const msg=$('deviceMsg'); if(msg) msg.textContent='Scheduling reboot…'; const r=await api('/api/admin/device/reboot',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({confirm:true})}); if(msg) msg.textContent=r.ok?'Reboot scheduled. The admin page will disconnect shortly.':('Reboot failed: '+(r.error||JSON.stringify(r))); if(!r.ok) alert('Reboot failed: '+(r.error||JSON.stringify(r)));}
function renderTouchControls(d){const devSel=$('touchDevice'), a=$('touchDisplayA'), b=$('touchDisplayB'), joined=$('touchJoined'); if(!devSel||!a||!b||!joined)return; const tb=d.touch?.binding||{}; devSel.innerHTML=(d.touch?.devices||[]).map(t=>`<option value="${esc(t.path)}" data-name="${esc(t.name)}" ${t.path===tb.device_path?'selected':''}>${esc(t.name)} · ${esc(t.path)}</option>`).join('') || '<option value="">No touch device detected</option>'; const outs=(d.outputs||[]); const opts=outs.map((o,i)=>`<option value="${i}">${esc(o.name||('display '+i))}</option>`).join('') || '<option value="0">display 0</option>'; a.innerHTML=opts; b.innerHTML=opts; const idxs=tb.target_display_indexes||[0]; a.value=String(idxs[0]??0); b.value=String(idxs[1]??1); joined.checked=!!tb.allow_joined_displays; toggleTouchJoined();}
function toggleTouchJoined(){const wrap=$('touchDisplayBWrap'); if(wrap) wrap.style.display=$('touchJoined')?.checked?'inline-flex':'none';}
async function saveTouchBinding(){const dev=$('touchDevice'); const joined=!!$('touchJoined')?.checked; const idxs=[Number($('touchDisplayA')?.value||0)]; if(joined) idxs.push(Number($('touchDisplayB')?.value||1)); if(joined&&idxs[0]===idxs[1]){alert('Choose two different displays for joined/tiled touch mode.');return;} if(joined&&!confirm('Joined/tiled mode maps this touchscreen across the active desktop for two-display Surface/NVIDIA-style systems. Continue?'))return; const payload={device_path:dev?.value||null,device_name:dev?.selectedOptions?.[0]?.dataset?.name||null,target_display_indexes:idxs,allow_joined_displays:joined}; const msg=$('displayMsg'); if(msg) msg.textContent='Applying touch binding…'; const r=await api('/api/admin/touch-binding',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(payload)}); if(msg) msg.textContent=r.ok?'Touch binding applied; labwc/kiosk services are restarting.':('Failed: '+(r.error||JSON.stringify(r))); setTimeout(refreshAll,4000);}
async function saveDisplayCount(){const v=Number($('displayCount').value||1); if(v>1&&!confirm('Enable '+v+' active displays? Touch coordinates may change until outputs settle.'))return; const msg=$('displayMsg'); if(msg) msg.textContent='Applying display count…'; const r=await api('/api/admin/display-count',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({max_displays:v})}); if(msg) msg.textContent=r.ok?'Display count applied; kiosk services are restarting.':('Failed: '+(r.error||JSON.stringify(r))); setTimeout(refreshAll,2500);}
async function backupClient(){if(!confirm('Create a client software backup archive? This excludes client identity, server URL, CA/certs, cached layouts, auth sessions, Chromium profiles, and previous backups.'))return; const msg=$('backupMsg'); if(msg) msg.textContent='Creating backup…'; const r=await api('/api/admin/client-backup',{method:'POST'}); if(r.ok){if(msg) msg.innerHTML='Backup created: <a class="btn" href="'+esc(r.download_url)+'">Download '+esc(r.filename)+'</a> · '+bytes(r.bytes);} else {if(msg) msg.textContent='Backup failed: '+(r.error||JSON.stringify(r));}}
async function loadLogs(){const target=$('logTarget').value; $('logs').textContent='Loading…'; const r=await api('/api/admin/logs?target='+encodeURIComponent(target)); $('logs').textContent=r.text || (r.logs?Object.entries(r.logs).map(([k,v])=>'## '+k+'\\n'+v).join('\\n\\n') : JSON.stringify(r,null,2));}
refreshAll(); setInterval(refreshAll, 8000);
</script></body></html>"""
from urllib.parse import unquote

PLAYER_HTML = r'''<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Screentra Cast Cached Player</title>
<style>
*{box-sizing:border-box}@font-face{font-family:'Berkshire Swash';font-style:normal;font-weight:400;font-display:swap;src:url('/assets/fonts/berkshire-swash-400.woff2') format('woff2')}@font-face{font-family:'Butcherman';font-style:normal;font-weight:400;font-display:swap;src:url('/assets/fonts/butcherman-400.woff2') format('woff2')}@font-face{font-family:'Creepster';font-style:normal;font-weight:400;font-display:swap;src:url('/assets/fonts/creepster-400.woff2') format('woff2')}@font-face{font-family:'Nosifer';font-style:normal;font-weight:400;font-display:swap;src:url('/assets/fonts/nosifer-400.woff2') format('woff2')}@font-face{font-family:'Festive';font-style:normal;font-weight:400;font-display:swap;src:url('/assets/fonts/festive-400.woff2') format('woff2')}@font-face{font-family:'Pinyon Script';font-style:normal;font-weight:400;font-display:swap;src:url('/assets/fonts/pinyon-script-400.woff2') format('woff2')}@font-face{font-family:'Mountains of Christmas';font-style:normal;font-weight:400;font-display:swap;src:url('/assets/fonts/mountains-of-christmas-400.woff2') format('woff2')}@font-face{font-family:'Mountains of Christmas';font-style:normal;font-weight:700;font-display:swap;src:url('/assets/fonts/mountains-of-christmas-700.woff2') format('woff2')} html,body,#player{margin:0;width:100vw;height:100vh;background:#000;overflow:hidden;color:#fff;font-family:system-ui,-apple-system,Segoe UI,sans-serif;cursor:none;container-type:size}.widget{position:absolute;overflow:hidden;cursor:none} iframe{background:#000;cursor:none}.fallback{display:grid;place-items:center;height:100vh;text-align:center;color:#94a3b8}.fallback strong{display:block;color:#e2e8f0;font-size:2rem;margin-bottom:.5rem}.clock,.date{display:flex;align-items:center;justify-content:center;width:100%;height:100%}iframe{background:#000;cursor:none}.was-link{display:inline-flex;align-items:center;gap:.45em;border:1px dashed rgba(125,211,252,.65);background:rgba(14,116,144,.16);color:#bae6fd;border-radius:999px;padding:.14em .55em;text-decoration:none}.was-link:after{content:'was link';font-size:.68em;letter-spacing:.08em;text-transform:uppercase;color:#7dd3fc}
</style>
</head>
<body><div id="player"><div class="fallback"><div><strong>Waiting for assigned layout</strong><span>Heartbeat will cache a layout when assigned.</span></div></div></div>
<script src="/assets/runtime/player-embed.js"></script>
<script>
const cachedServerUrl=__SCREENTRA_SERVER_URL__;
const cachedClientId=(typeof __SCREENTRA_CLIENT_ID__!=='undefined'?__SCREENTRA_CLIENT_ID__:'');
const CACHED_INTERACTIVE_TYPES={button:1,dropdown:1,radio:1,checkbox:1,'checkbox-list':1,textbox:1,keyboard:1};
function cachedRuntime(){const r=typeof window!=='undefined'?window.RipleyPreviewRenderer:null;return r&&typeof r.buildWidgetHTML==='function'?r:null;}
let currentHash='';
async function readTextBounded(response,maximum){const reader=response.body&&response.body.getReader?response.body.getReader():null;if(!reader)throw new Error('response body is unavailable');const decoder=new TextDecoder();let total=0,text='';try{while(true){const part=await reader.read();if(part.done){text+=decoder.decode();return text;}const value=part.value||new Uint8Array();total+=value.byteLength;if(total>maximum){try{await reader.cancel();}catch(_e){}throw new Error('response exceeds its size limit');}text+=decoder.decode(value,{stream:true});}}finally{reader.releaseLock();}}
function esc(s){return String(s??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));}
function normWidgetType(w){return (w.widget_type || w.type || '').toLowerCase().replace(/_/g,'-');}
function props(w){return w.props || w.properties || {};}
function cachedAssetUrl(u){const value=String(u||'');return value.startsWith('/uploads/')&&cachedServerUrl?cachedServerUrl+value:value;}
function isYouTubeUrl(u){return /(?:youtube\.com|youtu\.be)/i.test(String(u||''));}
function youtubeId(u){const s=String(u||'');let m=s.match(/[?&]v=([^&]+)/); if(m) return m[1]; m=s.match(/youtu\.be\/([^?&/]+)/); if(m) return m[1]; m=s.match(/youtube\.com\/(?:embed|shorts)\/([^?&/]+)/); return m?m[1]:'';}
function youtubeEmbedUrl(u,p){const id=youtubeId(u); const params=new URLSearchParams({autoplay:'1',mute:(p.mute||p.muted)?'1':'0',loop:'1',playsinline:'1',rel:'0'}); if(id) params.set('playlist',id); return id ? ('https://www.youtube.com/embed/'+encodeURIComponent(id)+'?'+params.toString()) : String(u||'');}
function cachedOpacity(value){const n=Number(value);return (Number.isFinite(n)?Math.max(0,Math.min(100,n))/100:1);}
function styleFor(w){const rx=Number(w.x)||0,ry=Number(w.y)||0,rw=Number(w.w??w.width)||0.1,rh=Number(w.h??w.height)||0.1,/* shared geometry rule: fractions iff all finite values are in [0,1] */percentMode=![rx,ry,rw,rh].every(v=>Number.isFinite(v)&&v>=0&&v<=1),x=percentMode?rx/100:rx,y=percentMode?ry/100:ry,ww=percentMode?rw/100:rw,hh=percentMode?rh/100:rh,z=Number(w.z)||1;return `left:${x*100}%;top:${y*100}%;width:${ww*100}%;height:${hh*100}%;z-index:${z};`;}
function wmoIcon(code){const m={'0':'☀️','1':'🌤️','2':'⛅','3':'☁️','45':'🌫️','48':'🌫️','51':'🌦️','53':'🌦️','55':'🌦️','61':'🌧️','63':'🌧️','65':'🌧️','71':'❄️','73':'❄️','75':'❄️','80':'🌦️','81':'🌧️','82':'🌧️','95':'⛈️','96':'⛈️','99':'⛈️'};return m[String(code)]||'🌤️';}
function wmoIconHtml(code,p,staticOnly=false){const key=String(code),custom=p&&p.custom_icons&&p.custom_icons[key];if(custom)return `<img src="${esc(custom)}" style="width:100%;height:100%;object-fit:contain;">`;const slugs={'0':'clear-day','1':'mostly-clear-day','2':'partly-cloudy-day','3':'overcast-day','45':'fog-day','48':'overcast-day-fog','51':'drizzle','53':'drizzle','55':'extreme-drizzle','61':'rain','63':'rain','65':'extreme-rain','71':'snow','73':'snow','75':'extreme-snow','80':'partly-cloudy-day-rain','81':'overcast-day-rain','82':'extreme-day-rain','95':'thunderstorms-day','96':'thunderstorms-day-hail','99':'extreme-thunderstorms-day','0_night':'clear-night','1_night':'mostly-clear-night','2_night':'partly-cloudy-night','3_night':'overcast-night','45_night':'fog-night','48_night':'overcast-night-fog','80_night':'partly-cloudy-night-rain','81_night':'overcast-night-rain','82_night':'extreme-night-rain','95_night':'thunderstorms-night','96_night':'thunderstorms-night-hail','99_night':'extreme-thunderstorms-night-hail'},slug=slugs[key]||'partly-cloudy-day',prefix=staticOnly?'/assets/weather/meteocons/fill-static/':'/assets/weather/meteocons/fill/';return `<img class="ripley-weather-icon" src="${prefix}${slug}.svg?v=20261030100000-weather-animation-budget" alt="Weather" loading="eager" decoding="async" style="display:block;width:100%;height:100%;object-fit:contain;">`;}
function weatherAlertMarkup(slug,label){return '<img class="ripley-weather-alert-icon" src="/assets/weather/meteocons/fill-static/'+slug+'.svg" alt="'+esc(label)+'" loading="eager" decoding="async" style="display:block;width:100%;height:100%;object-fit:contain;">';}
function weatherAlertColorCodeHtml(alerts){const items=Array.isArray(alerts)?alerts.filter(Boolean).map(String):(alerts?[String(alerts)]:[]);if(!items.length)return '';const label=items.join(', '),lower=label.toLowerCase(),slug=/warning/.test(lower)?'code-red':/watch/.test(lower)?'code-orange':/advisory|statement|outlook/.test(lower)?'code-yellow':'code-purple';return weatherAlertMarkup(slug,label);}
function weatherAlertConditionHtml(alerts){const items=Array.isArray(alerts)?alerts.filter(Boolean).map(String):(alerts?[String(alerts)]:[]);if(!items.length)return '';const label=items.join(', '),lower=label.toLowerCase();let slug=null;if(/flood/.test(lower))slug='extreme-rain';else if(/fog|low visibility/.test(lower))slug='fog-day';else if(/thunder|lightning|severe/.test(lower))slug='extreme-thunderstorms-day';else if(/snow|blizzard|winter|ice|freez/.test(lower)&&!/squall/.test(lower))slug='extreme-snow';return slug?weatherAlertMarkup(slug,label):'';}
function weatherFor(p,i){const d=p._weather_data||{},q=d.daily||{},codes=q.weather_code_day||q.weather_code||q.weathercode||[],code=codes[i]??d.current_weather?.weather_code??d.current_weather?.weathercode??2,winds=q.wind_speed||q.windspeed||[],windRaw=winds[i]??d.current_weather?.windspeed??0,alertSeries=q.weather_alerts||q.weather_alert||[],alertValue=alertSeries[i],alerts=Array.isArray(alertValue)?alertValue.filter(Boolean).map(String):(alertValue?[String(alertValue)]:[]),metric=String(p.unit||(p.units==='metric'?'C':'F')).toUpperCase()!=='F',sourceF=d.source==='noaa_nws',display=v=>{if(v==null||Number.isNaN(Number(v)))return '';const n=Number(v);return Math.round(sourceF?(metric?(n-32)*5/9:n):(metric?n:n*9/5+32));},highRaw=q.temperature_2m_max?.[i]??d.current_weather?.temperature,lowRaw=q.temperature_2m_min?.[i]??highRaw,currentRaw=d.current_weather?.temperature??highRaw,descriptions={'0':'Clear','1':'Mainly clear','2':'Partly cloudy','3':'Overcast','45':'Fog','48':'Rime fog','51':'Light drizzle','53':'Moderate drizzle','55':'Dense drizzle','61':'Slight rain','63':'Moderate rain','65':'Heavy rain','71':'Slight snow','73':'Moderate snow','75':'Heavy snow','80':'Rain showers','81':'Heavy rain showers','82':'Violent rain showers','95':'Thunderstorm','96':'Thunderstorm with hail','99':'Severe thunderstorm'};return {code,icon:wmoIcon(code),current:display(currentRaw),high:display(highRaw),low:display(lowRaw),alerts:alerts,alerts_text:alerts.join(' / '),desc:d.source==='unavailable'?'':(descriptions[String(code)]||''),precip:q.precipitation_probability_max?.[i]??0,wind:Math.round(Number(windRaw||0)*(metric?1.60934:1)),unit:metric?'°C':'°F',windUnit:metric?'km/h':'mph'};}
function calendarOverrideMatches(event,override){const type=String(override&&(override.match_type||override.match)||(override&&override.uid?'uid':'title')).toLowerCase(),value=String(override&&(override.match_value||override.value||(type==='uid'?override.uid:override.title))||'').trim();if(!value)return false;if(override.source_date&&String(override.source_date)!==String(event.source_date||''))return false;if(type==='uid')return String(event.uid||'').trim()===value;return String(event.summary||'').trim().toLocaleLowerCase()===value.toLocaleLowerCase();}function applyCalendarOverrides(events,overrides,timeFormat){const list=Array.isArray(overrides)?overrides:[];return(Array.isArray(events)?events:[]).map(event=>{const o=list.find(item=>calendarOverrideMatches(event,item));if(!o)return event;const date=/^\d{4}-\d{2}-\d{2}$/.test(String(o.date||''))?String(o.date):event.date,corrected=String(o.time||''),match=corrected.match(/^(\d{1,2}):(\d{2})$/);let time=event.time;if(match){const hour=Number(match[1]),minute=Number(match[2]);if(hour>=0&&hour<=23&&minute>=0&&minute<=59)time=timeFormat==='24'?String(hour).padStart(2,'0')+':'+String(minute).padStart(2,'0'):(hour%12||12)+':'+String(minute).padStart(2,'0')+' '+(hour>=12?'PM':'AM');}return Object.assign({},event,{date,time,sort_time:match?Number(match[1])*60+Number(match[2]):event.sort_time,override_applied:true});});}function parseCalendarText(raw,maxEvents,timeFormat,overrides){const unfolded=String(raw||'').replace(/\r?\n[ \t]/g,''),out=[];const blocks=unfolded.match(/BEGIN:VEVENT[\s\S]*?END:VEVENT/g)||[];blocks.forEach(block=>{const start=(block.match(/(?:^|\n)DTSTART(?:;[^:]+)?:([^\n]+)/)||[])[1],uid=((block.match(/(?:^|\n)UID:(.*)/)||[])[1]||'').trim(),summary=((block.match(/(?:^|\n)SUMMARY:(.*)/)||[])[1]||'').trim(),location=((block.match(/(?:^|\n)LOCATION:(.*)/)||[])[1]||'').trim();if(!start||!summary)return;const date=start.match(/^(\d{4})(\d{2})(\d{2})/);if(!date)return;const hh=(start.match(/T(\d{2})(\d{2})/)||[])[1],mm=(start.match(/T\d{2}(\d{2})/)||[])[1];let time='All day';if(hh!=null){const n=Number(hh);time=timeFormat==='24'?String(n).padStart(2,'0')+':'+(mm||'00'):(n%12||12)+':'+(mm||'00')+' '+(n>=12?'PM':'AM');}out.push({uid,summary,location,time,date:date[1]+'-'+date[2]+'-'+date[3],source_date:date[1]+'-'+date[2]+'-'+date[3],source_start:start,sort_time:hh==null?0:Number(hh)*60+Number(mm||'0')});});const today=new Date().toISOString().slice(0,10);return applyCalendarOverrides(out,overrides,timeFormat).filter(e=>e.date>=today).sort((a,b)=>a.date.localeCompare(b.date)||(Number(a.sort_time)||0)-(Number(b.sort_time)||0)||a.summary.localeCompare(b.summary)).slice(0,Math.max(1,Math.min(30,Number(maxEvents)||7)));}
function calendarFor(p,i){return Array.isArray(p._calendar_events)?p._calendar_events[i]||null:null;}
async function loadCalendar(p,layoutId,widgetId){if(!layoutId||!widgetId)return;const url='/api/ics-proxy?layout_id='+encodeURIComponent(layoutId)+'&widget_id='+encodeURIComponent(widgetId);for(let attempt=0;attempt<3;attempt++){try{const r=await fetch(url,{cache:'no-store'});if(!r.ok){if([429,502,503,504].includes(r.status)&&attempt<2){await new Promise(resolve=>setTimeout(resolve,3500));continue;}throw new Error('calendar '+r.status);}const t=await readTextBounded(r,4*1024*1024);p._calendar_events=parseCalendarText(t,p.max_events,p.time_format==='24'?'24':'12',p.calendar_time_overrides);return;}catch(_e){if(attempt<2){await new Promise(resolve=>setTimeout(resolve,3500));continue;}p._calendar_events=[];}}}
function repeatCount(p,e){const r=e.repeat||{},t=String(p._widget_type||p.widget_type||'').toLowerCase();if(r.group&&t==='traffic'){const available=cachedTrafficRelevantEvents(p,p.traffic_variable).length,requested=Math.max(1,Math.min(30,Number(p.max_events)||Number(r.count)||1));return p.hide_if_empty===true?Math.min(requested,available):requested;}if(r.group&&t==='calendar'){const requested=Math.max(1,Math.min(30,Number(p.max_events)||Number(r.count)||5)),es=Array.isArray(p.template_elements)?p.template_elements:[],hasCalendarExemplar=es.some(item=>{const q=item&&item.props||{},source=q.variable_source||(item&&item.type==='variable_icon'?'weather':'date');return source==='calendar'&&!(item.repeat&&item.repeat.group);});return hasCalendarExemplar?Math.max(1,requested-1):requested;}return r.group?Math.max(1,Math.min(14,Number(p.shown_days)||Number(r.count)||4)):Math.max(1,Number(r.count)||1);}
function repeatSizingCount(p,e){const actual=repeatCount(p,e),r=e.repeat||{};if(!r.group)return actual;const es=Array.isArray(p.template_elements)?p.template_elements:[],preserves=es.some(item=>{const q=item&&item.repeat||{};return q.group===r.group&&(q.preserve_size===true||q.preserve_size===1||/^(true|1|yes|on)$/i.test(String(q.preserve_size||'')));});if(!preserves)return actual;const t=String(p._widget_type||p.widget_type||p.type||'').toLowerCase();let requested;if(t==='traffic')requested=Number(p.max_events)||Number(r.count)||3;else if(t==='calendar')requested=Number(p.max_events)||Number(r.count)||5;else requested=Number(p.shown_days)||Number(r.count)||4;return Math.max(actual,Math.min(30,requested));}
function groupMetrics(es){const g={};es.forEach(e=>{const id=e.repeat&&e.repeat.group;if(!id)return;const r=e.repeat,x=Number(e.x)||0,y=Number(e.y)||0,w=Number(e.width)||120,h=Number(e.height)||80,m=g[id]||(g[id]={minX:x,minY:y,maxX:x+w,maxY:y+h,gapX:Number(r.gap_x)||0,gapY:Number(r.gap_y)||0,mode:r.mode||'rows'});m.minX=Math.min(m.minX,x);m.minY=Math.min(m.minY,y);m.maxX=Math.max(m.maxX,x+w);m.maxY=Math.max(m.maxY,y+h);});return g;}
function templateEl(e,p,i,g,dw,dh){const q=Object.assign({},e.props||{}),r=e.repeat||{},m=r.group&&g[r.group];if(i&&q.variable_source!=='calendar'){const n=Number(q.day_offset??q.weather_day_offset)||0;q.day_offset=n+i;q.weather_day_offset=n+i;}let x=Number(e.x)||0,y=Number(e.y)||0,w=Number(e.width)||120,h=Number(e.height)||80;if(m){const mode=m.mode||r.mode||'rows',order=String(r.order||'').toLowerCase().replace(/_/g,'-');if(mode==='columns'){if(i)x+=i*(m.maxX-m.minX+m.gapX);}else if(order==='bottom-up'){const sizing=repeatSizingCount(p,e),rowStep=(m.maxY-m.minY)+m.gapY,requiredHeight=m.maxY+Math.max(0,sizing-1)*rowStep,canvasHeight=Math.max(Number(p.template_height)||0,requiredHeight);y=canvasHeight-(m.maxY-m.minY)+y-m.minY-i*rowStep;}else if(i)y+=i*(m.maxY-m.minY+m.gapY);}const a=q.align||'center',j=a==='left'?'flex-start':a==='right'?'flex-end':'center';let st=`position:absolute;box-sizing:border-box;left:${x/dw*100}%;top:${y/dh*100}%;width:${w/dw*100}%;height:${h/dh*100}%;display:flex;align-items:center;justify-content:${j};text-align:${a};overflow:hidden;z-index:${Number(e.z)||0};color:${q.color||'#fff'};font-family:${cachedFontFamily(q)};font-size:clamp(4px,min(calc(${(Number(q.font_size)||24)/dw*100}cqw),calc(${(Number(q.font_size)||24)/dh*100}cqh)),${(Number(q.font_size)||24)*4}px);font-weight:${['variable_icon','variable_text','variable','date'].includes(e.type)?800:(q.font_weight||700)};line-height:1.08;`;let inner='';if(e.type==='rectangle')st+=`background:${q.color||'#1e293b'};opacity:${cachedOpacity(q.opacity)};border-radius:${cachedCornerRadiusCss(q)};`;else if(e.type==='text')inner=esc(q.content||q.text||'Text');else if(e.type==='image'){const fit=['cover','contain','fill','none','scale-down'].includes(q.fit)?q.fit:'contain',radius=Number(q.radius)||0;inner=`<img src="${esc(cachedAssetUrl(q.url||q.src||''))}" style="display:block;width:100%;height:100%;object-fit:${fit};border-radius:${radius}px;">`;}else if(['variable_icon','variable_text','variable','date'].includes(e.type)){const k=q.variable_key||'';if(q.variable_source==='calendar'){const base=Number(q.calendar_event_index??(r.group?0:(q.day_offset??q.weather_day_offset)))||0,idx=Math.max(0,Math.min(29,base+(r.group?i+1:0))),ev=calendarFor(p,idx);if(k==='calendar_event_title')inner=esc(ev?.summary||'');else if(k==='calendar_event_time')inner=esc(ev?.time||'');else if(k==='calendar_event_location')inner=esc(ev?.location||'');else if(k==='calendar_event_date'){const d=ev?new Date(ev.date+'T00:00:00'):null;inner=esc(d&&!isNaN(d)?d.toLocaleDateString(undefined,{month:'short',day:'numeric',year:'numeric'}):'');}}else {const source=q.variable_source||(e.type==='variable_icon'?'weather':'date');if(source==='weather'){const wx=weatherFor(p,Math.max(0,Math.min(6,Number(q.day_offset??q.weather_day_offset)||0))),alertDay=Math.max(0,Math.min(6,Number(q.day_offset??q.weather_day_offset)||0))===0;if(k==='weather_icon'&&q.weather_icon_alerts&&alertDay&&wx.alerts.length)inner=weatherAlertConditionHtml(wx.alerts);else if(k==='weather-alert-code'&&(e.type==='variable_icon'||q.display_mode==='weather_icon'))inner=weatherAlertColorCodeHtml(wx.alerts);else if((k==='weather_alerts'||k==='weather-alerts')&&(e.type==='variable_icon'||q.display_mode==='weather_icon'))inner=weatherAlertConditionHtml(wx.alerts);else if(k==='weather_icon'||e.type==='variable_icon'||q.display_mode==='weather_icon')inner=wmoIconHtml(wx.code,p,false);else if(k==='current_temp')inner=esc(wx.current===''?'':wx.current+wx.unit);else if(k==='high_temp')inner=esc(wx.high===''?'':'High '+wx.high+wx.unit);else if(k==='low_temp')inner=esc(wx.low===''?'':'Low '+wx.low+wx.unit);else if(k==='weather_description')inner=esc(wx.desc);else if(k==='weather_alerts'||k==='weather-alerts'||k==='weather-alert-code')inner=esc(wx.alerts_text);else if(k==='precip_chance')inner=esc(wx.precip+'%');else if(k==='wind_speed')inner=esc(wx.wind===''?'':'Wind '+wx.wind+' '+wx.windUnit);else inner=esc(q.default_text||q.label||k);}else if(source==='traffic'){inner=esc(cachedTrafficVariableText(p,k,i));}else if(source==='date'){const d=new Date();d.setDate(d.getDate()+(Number(q.day_offset??q.weather_day_offset)||0));if(k==='day_name')inner=esc(d.toLocaleDateString(undefined,{weekday:'long'}));else if(k==='date_number')inner=esc(String(d.getDate()));else if(k==='month_day')inner=esc(d.toLocaleDateString(undefined,{month:'short',day:'numeric'}));else inner=esc(d.toLocaleDateString(undefined,{weekday:'long',month:'short',day:'numeric'}));}else inner=esc(q.default_text||q.label||k);}}else inner=esc(q.label||e.type||'');return `<div style="${st}">${inner}</div>`;}
function templateHtml(w){const p=props(w),es=Array.isArray(p.template_elements)?p.template_elements:[];if(!es.length)return '';const g=groupMetrics(es);let dw=Number(p.template_width)||760,dh=Number(p.template_height)||427.5;es.forEach(e=>{dw=Math.max(dw,(Number(e.x)||0)+(Number(e.width)||120));dh=Math.max(dh,(Number(e.y)||0)+(Number(e.height)||80));});es.forEach(e=>{const r=e.repeat||{},m=r.group&&g[r.group],count=repeatSizingCount(p,e);if(!m||!r.group)return;const stepX=(m.maxX-m.minX)+m.gapX,stepY=(m.maxY-m.minY)+m.gapY;if((m.mode||r.mode||'rows')==='columns')dw=Math.max(dw,m.maxX+Math.max(0,count-1)*stepX);else dh=Math.max(dh,m.maxY+Math.max(0,count-1)*stepY);});return `<div style="position:relative;width:100%;height:100%;overflow:hidden;container-type:size;">${es.slice().sort((a,b)=>(Number(a.z)||0)-(Number(b.z)||0)).map(e=>Array.from({length:repeatCount(p,e)},(_,i)=>templateEl(e,p,i,g,dw,dh)).join('')).join('')}</div>`;}
async function loadWeather(p){const lat=Number(p.lat||0),lon=Number(p.lon||0);if(!lat||!lon)return;try{const r=await fetch(`/api/weather/forecast?lat=${encodeURIComponent(lat)}&lon=${encodeURIComponent(lon)}`,{cache:'no-store'});if(r.ok)p._weather_data=JSON.parse(await readTextBounded(r,4*1024*1024));}catch(_e){}}
async function loadTraffic(p,widgetId){const lat=Number(p.lat||0),lon=Number(p.lon||0);if(!lat||!lon){p._traffic_data={configured:false,available:false,events:[]};return;}try{const radius=Math.max(1,Math.min(100,Number(p.radius_miles)||25)),r=await fetch(`/api/traffic/events?lat=${encodeURIComponent(lat)}&lon=${encodeURIComponent(lon)}&radius_miles=${encodeURIComponent(radius)}`,{cache:'no-store'});if(!r.ok)throw new Error('traffic '+r.status);p._traffic_data=JSON.parse(await readTextBounded(r,4*1024*1024));if(typeof filterTrafficEvents==='function'&&p._traffic_data.configured!==false&&p._traffic_data.available!==false)p._traffic_data.events=filterTrafficEvents(p._traffic_data.events,p,widgetId);}catch(_e){p._traffic_data={configured:false,available:false,events:[],message:'Traffic provider unavailable'};}}
const TRAFFIC_CLOSURE_STATE_KEY='screentra-cast.traffic-closure-tracking.v1',TRAFFIC_DAY_MS=86400000;function trafficReadState(){try{const raw=window.localStorage&&window.localStorage.getItem(TRAFFIC_CLOSURE_STATE_KEY),parsed=raw?JSON.parse(raw):{};return parsed&&typeof parsed==='object'&&!Array.isArray(parsed)?parsed:{};}catch(_e){return {};}}function trafficWriteState(state){try{if(window.localStorage)window.localStorage.setItem(TRAFFIC_CLOSURE_STATE_KEY,JSON.stringify(state));}catch(_e){}}function trafficEventKey(e){const id=String(e&&e.id||'').trim();if(id)return 'id:'+id;const fields=[e&&e.category,e&&e.event_type,e&&e.road,e&&e.direction,e&&e.description,e&&e.latitude,e&&e.longitude].map(v=>String(v==null?'':v).trim().toLowerCase()),fallback=fields.join('|');return fallback.replace(/^\|+|\|+$/g,'')?'fallback:'+fallback:'';}function trafficIsClosure(e){const category=String(e&&e.category||'').trim().toLowerCase(),type=String(e&&e.event_type||'').trim().toLowerCase(),description=String(e&&e.description||'').trim().toLowerCase(),lane=String(e&&e.lane_status||'').trim().toLowerCase();return category==='closure'||type.includes('closure')||/\b(?:closed|closure|closing)\b/.test(description+' '+lane);}function filterTrafficEvents(events,props,widgetId){const list=Array.isArray(events)?events:[],o=props||{},scope=String(widgetId||o._traffic_widget_id||'traffic-widget'),state=trafficReadState(),manual=o.manual_closure_blocking===true,active={};list.forEach(e=>{if(!trafficIsClosure(e))return;const key=trafficEventKey(e);if(key)active[key]=true;});let records=Array.isArray(o.blocked_closures)?o.blocked_closures:[];if(manual){const pruned=records.filter(r=>{const key=String(r&&r.key||trafficEventKey(r)||'');return key&&active[key];});if(pruned.length!==records.length)o.blocked_closures=pruned;records=pruned;}const blocked={};if(manual)records.forEach(r=>{const key=String(r&&r.key||trafficEventKey(r)||'');if(key)blocked[key]=true;});if(o.hide_long_term_closures!==true){if(state[scope]){delete state[scope];trafficWriteState(state);}return list.filter(e=>!trafficIsClosure(e)||!blocked[trafficEventKey(e)]);}const days=Math.max(1,Math.min(3650,Number(o.long_term_closure_days)||5)),cutoff=days*TRAFFIC_DAY_MS,now=Date.now(),tracked=state[scope]&&typeof state[scope]==='object'?state[scope]:{},visible=[];list.forEach(e=>{if(!trafficIsClosure(e)){visible.push(e);return;}const key=trafficEventKey(e);if(!key){visible.push(e);return;}if(blocked[key])return;let first=Number(tracked[key]);if(!Number.isFinite(first)||first>now)first=now;tracked[key]=first;if(now-first<cutoff)visible.push(e);});Object.keys(tracked).forEach(key=>{if(!active[key])delete tracked[key];});state[scope]=tracked;trafficWriteState(state);return visible;}
function cachedTrafficEvents(p){const live=p&&p._traffic_data&&Array.isArray(p._traffic_data.events)?p._traffic_data.events:null;return live||[];}
function cachedTrafficKind(e){return String(e&&((e.category||e.type||e.incident_type)||'event')).toLowerCase();}
function cachedTrafficDescription(e){return String(e&&((e.description||e.headline||e.message)||''));}
function cachedTrafficRelevantEvents(p,key){const events=cachedTrafficEvents(p),k=key||'traffic_summary',terms=k==='traffic_incidents'?['crash','incident']:k==='traffic_closures'?['closure']:k==='traffic_delays'?['delay','congestion']:k==='traffic_crashes_closures'?['crash','closure']:null;return terms?events.filter(e=>terms.some(term=>cachedTrafficKind(e).includes(term))):events;}
function cachedTrafficVariableText(p,key,index){const events=cachedTrafficRelevantEvents(p,key),k=key||'traffic_summary';if(k==='traffic_crashes_closures'){const event=events[Math.min(Math.max(0,Number(index)||0),Math.max(0,events.length-1))];return String(event?cachedTrafficDescription(event):'');}return String(events.length)+' traffic event'+(events.length===1?'':'s');}
function cachedDateText(d,fmt){const months=['January','February','March','April','May','June','July','August','September','October','November','December'],days=['Sunday','Monday','Tuesday','Wednesday','Thursday','Friday','Saturday'],shortMonths=months.map(x=>x.slice(0,3)),shortDays=days.map(x=>x.slice(0,3)),tokens={YYYY:String(d.getFullYear()),YY:String(d.getFullYear()).slice(-2),MMMM:months[d.getMonth()],MMM:shortMonths[d.getMonth()],MM:String(d.getMonth()+1).padStart(2,'0'),M:String(d.getMonth()+1),dddd:days[d.getDay()],ddd:shortDays[d.getDay()],DD:String(d.getDate()).padStart(2,'0'),D:String(d.getDate())};return String(fmt||'dddd, MMMM D').replace(/YYYY|MMMM|dddd|MMM|ddd|MM|DD|YY|M|D/g,m=>tokens[m]);}
function cachedWeatherUpdatedNote(d){const meta=(d&&d.weather_meta)||{},off=d&&d.offline_cache;if(!(off&&off.cached)&&!meta.stale)return '';const at=new Date((off&&off.saved_at)||meta.last_updated||meta.fetched_at||'');const when=Number.isNaN(at.getTime())?'':at.toLocaleString([], {month:'short',day:'numeric',hour:'numeric',minute:'2-digit'});return `<div style="opacity:.65;font-size:.7em;margin-top:.6em;">Offline · last updated ${esc(when)}</div>`;}
function cachedOfflineNote(d){const off=d&&d.offline_cache;if(!(off&&off.cached))return '';const at=new Date(off.saved_at||'');const when=Number.isNaN(at.getTime())?'':at.toLocaleString([], {month:'short',day:'numeric',hour:'numeric',minute:'2-digit'});return `<div style="opacity:.65;font-size:.75em;margin-top:.6em;">Offline · last updated ${esc(when)}</div>`;}
function cachedClassicWeather(p){const d=p._weather_data,color=p.color||'#fff',ff=cachedFontFamily(p);if(!d||!d.daily){return `<div style="width:100%;height:100%;display:grid;place-items:center;color:${color};font-family:${ff};font-size:4rem;">${esc(p.location||'Weather')}</div>`;}const tpl=String(p.template||'3day'),n=tpl==='today'?1:(tpl==='5day'?6:(tpl==='7day'?7:4)),times=(d.daily.time||[]).slice(0,n),now=weatherFor(p,0),dayName=(t,i)=>{if(i===0)return 'Today';const dt=new Date(String(t)+'T12:00:00');return Number.isNaN(dt.getTime())?'':dt.toLocaleDateString([], {weekday:'short'});};const rows=times.map((t,i)=>{const w=weatherFor(p,i);return `<div style="display:flex;align-items:center;justify-content:space-between;background:rgba(255,255,255,.05);border-radius:.3em;padding:.5em .6em;"><span style="flex:1">${esc(dayName(t,i))}</span><span style="flex:1;text-align:center">${esc(w.icon)}</span><span style="flex:1;text-align:right"><strong>${esc(w.high)}${esc(w.unit)}</strong> <span style="opacity:.6">${esc(w.low)}${esc(w.unit)}</span></span></div>`;}).join('');return `<div style="width:100%;height:100%;box-sizing:border-box;padding:.4em;color:${color};font-family:${ff};font-size:2.6vh;display:flex;flex-direction:column;gap:.5em;"><div style="display:flex;justify-content:space-between;align-items:baseline;"><strong>${esc(p.location||'')}</strong><strong style="font-size:1.6em">${esc(now.current)}${esc(now.unit)}</strong></div>${rows}${cachedWeatherUpdatedNote(d)}</div>`;}
function cachedClockFormat(p){const raw=String((p&&p.format)||''),secs=!!(p&&(p.show_seconds===true||p.show_seconds==='true'));if(raw==='HH:mm'||raw==='HH:mm:ss'||raw==='hh:mm A'||raw==='hh:mm:ss A')return raw;if(raw==='12h')return secs?'hh:mm:ss A':'hh:mm A';return secs?'HH:mm:ss':'HH:mm';}
function cachedClockText(d,fmt){const h24=d.getHours(),h12=h24%12||12,minutes=String(d.getMinutes()).padStart(2,'0'),seconds=String(d.getSeconds()).padStart(2,'0'),ampm=h24>=12?'PM':'AM';return String(fmt||'HH:mm').replace(/HH|hh|ss|H|h|mm|m|s|A/g,m=>({HH:String(h24).padStart(2,'0'),hh:String(h12).padStart(2,'0'),ss:seconds,H:String(h24),h:String(h12),mm:minutes,m:String(d.getMinutes()),s:String(d.getSeconds()),A:ampm}[m]));}
function cachedFontFamily(p){const raw=String((p&& (p.font_family||p.fontFamily))||'').toLowerCase();if(raw.includes('berkshire swash'))return "'Berkshire Swash',sans-serif";if(raw.includes('butcherman'))return "'Butcherman',sans-serif";if(raw.includes('creepster'))return "'Creepster',sans-serif";if(raw.includes('nosifer'))return "'Nosifer',sans-serif";if(raw.includes('festive'))return "'Festive',sans-serif";if(raw.includes('pinyon script'))return "'Pinyon Script',sans-serif";if(raw.includes('mountains of christmas'))return "'Mountains of Christmas',sans-serif";const synced=(window.__SYNCED_FONT_FAMILIES||[]).find(f=>raw.split(',')[0].replace(/['"]/g,'').trim()===String(f).toLowerCase());if(synced)return "'"+synced+"',system-ui,sans-serif";return "system-ui,-apple-system,'Segoe UI',sans-serif";}
function cachedCornerRadiusCss(p){const base=Number(p&&p.radius!=null?p.radius:0)||0,get=k=>Number(p&&p[k]!=null?p[k]:base)||0;return get('radius_tl')+'px '+get('radius_tr')+'px '+get('radius_br')+'px '+get('radius_bl')+'px';}
function cachedCornerRadiusClipCss(p){return `inset(0 round ${cachedCornerRadiusCss(p)})`; }
function cachedDesignWidth(){const d=typeof document!=='undefined'&&document.documentElement&&document.documentElement.dataset;return d&&d.ripleyOrientation==='portrait'?540:960;}
function cachedResponsiveFontSize(value){const size=Math.max(1,Number(value)||1);return `clamp(6px,calc(${size/cachedDesignWidth()*100}cqw),${size*4}px)`;}
function countdownFontSize(p){return Math.max(8,Math.min(160,Number(p.font_size||p.fontSize||48)||48));}
function countdownText(node,now){const get=(name)=>node.getAttribute?node.getAttribute(name):(node.dataset||{})[name.slice(5).split('-').map((part,i)=>i?part[0].toUpperCase()+part.slice(1):part).join('')]||'',mode=get('data-countdown-mode')||'date',unit=get('data-countdown-duration-unit')||'minutes',value=Math.max(1,Number(get('data-countdown-duration-value'))||1),started=Number(get('data-countdown-started-at'))||now,target=mode==='duration'?started+value*({seconds:1000,minutes:60000,hours:3600000,days:86400000}[unit]||60000):new Date(get('data-countdown-target-date')||'').getTime(),diff=Math.max(0,target-now),expiry=get('data-countdown-expiry-text')||'Time\u2019s up!';if(!Number.isFinite(target)||target<=0)return get('data-countdown-invalid-text')||'Choose a date and time';if(diff<=0)return expiry;const d=Math.floor(diff/86400000),h=Math.floor(diff%86400000/3600000),m=Math.floor(diff%3600000/60000),s=Math.floor(diff%60000/1000);return d?d+'d '+h+'h':h?h+'h '+m+'m':m?m+'m '+s+'s':s+'s';}
function tickCountdowns(){const now=Date.now();document.querySelectorAll('[data-countdown-widget]').forEach(node=>{const value=node.querySelector('.countdown-value');if(value)value.textContent=countdownText(node,now);});}
function cachedCameraFilterName(value){return ['none','grayscale','sepia','halloween'].includes(value)?value:'none';}
function cachedCameraFilterCss(value){return ({none:'none',grayscale:'grayscale(1)',sepia:'sepia(1)',halloween:'saturate(1.35) contrast(1.15) hue-rotate(300deg)'})[cachedCameraFilterName(value)];}
function cachedCameraFilterOverlay(value,id){return cachedCameraFilterName(value)==='halloween'?`<span data-camera-filter-overlay="halloween" data-camera-filter-overlay-id="${esc(id||'')}" aria-hidden="true" style="position:absolute;inset:0;pointer-events:none;background:linear-gradient(135deg,rgba(249,115,22,.34),rgba(88,28,135,.42));mix-blend-mode:screen;opacity:.8;"></span>`:'';}
function initCachedCameraWidgets(widgets){const nodes=document.querySelectorAll('[data-camera-widget-id]');nodes.forEach(node=>{const id=node.getAttribute('data-camera-widget-id'),widget=(widgets||[]).find(item=>String(item.id)===String(id)),p=widget&&props(widget);if(!p||p.capture_enabled!==true||!navigator.mediaDevices||typeof navigator.mediaDevices.getUserMedia!=='function'||node.tagName!=='VIDEO')return;const facing=['user','environment','left','right'].includes(p.facing_mode)?p.facing_mode:'environment';const constraints={video:{facingMode:{ideal:facing},width:{ideal:1280,max:1280},height:{ideal:720,max:720},frameRate:{ideal:30,max:30}},audio:false};node.muted=true;node.autoplay=true;node.playsInline=true;navigator.mediaDevices.getUserMedia(constraints).then(stream=>{node.srcObject=stream;const result=typeof node.play==='function'?node.play():null;if(result&&typeof result.catch==='function')result.catch(()=>{});}).catch(()=>{});});}
function parseVideoWaitAfter(value){var text=String(value==null?'':value).trim().toLowerCase().replace(/\s*(?:seconds?|secs?|s)\s*$/,'').trim(),range=text.match(/^(\d+(?:\.\d+)?)\s*[-–—]\s*(\d+(?:\.\d+)?)$/),min,max;if(range){min=Number(range[1]);max=Number(range[2]);}else if(/^\d+(?:\.\d+)?$/.test(text)){min=max=Number(text);}else{return{min:0,max:0};}if(!Number.isFinite(min)||!Number.isFinite(max))return{min:0,max:0};min=Math.max(0,Math.min(86400,min));max=Math.max(0,Math.min(86400,max));if(max<min){var swap=min;min=max;max=swap;}return{min:min,max:max};}
function videoWaitAfterSeconds(value){var parsed=parseVideoWaitAfter(value);if(parsed.max<=parsed.min)return parsed.min;var random=Math.max(0,Math.min(.999999999,Math.random()));return Number.isInteger(parsed.min)&&Number.isInteger(parsed.max)?parsed.min+Math.floor(random*(parsed.max-parsed.min+1)):parsed.min+(parsed.max-parsed.min)*random;}
function videoWaitAfterHasDelay(value){return parseVideoWaitAfter(value).max>0;}
function shuffleCachedImagePlaylist(list){const a=list.slice();for(let i=a.length-1;i>0;i--){const j=Math.floor(Math.random()*(i+1)),t=a[i];a[i]=a[j];a[j]=t;}return a;}
function initCachedImageWidgets(widgets){const nodes=document.querySelectorAll('[data-image-widget-id]');nodes.forEach(node=>{const id=node.getAttribute('data-image-widget-id'),widget=(widgets||[]).find(item=>String(item.id)===String(id)),p=widget&&props(widget),list=p&&Array.isArray(p.playlist)&&p.playlist.length?p.playlist:(p&&p.url?[{url:p.url}]:[]);if(list.length<2)return;let ordered=p.shuffle?shuffleCachedImagePlaylist(list):list.slice(),index=0,timer=null,stopped=false;node.__imageStop&&node.__imageStop();const show=()=>{const item=ordered[index];if(item&&item.url)node.src=cachedAssetUrl(String(item.url));};const schedule=()=>{if(stopped)return;const item=ordered[index],seconds=Math.max(1,Math.min(3600,Number(item&&item.duration)||Number(p.slide_duration)||10));timer=setTimeout(advance,seconds*1000);};const advance=()=>{index++;if(index>=ordered.length){if(p.loop===false){stopped=true;return;}ordered=p.shuffle?shuffleCachedImagePlaylist(list):list.slice();index=0;}show();schedule();};show();schedule();node.__imageStop=()=>{stopped=true;if(timer)clearTimeout(timer);timer=null;};});}
function initCachedVideoWidgets(widgets){const nodes=document.querySelectorAll('[data-video-widget-id]');nodes.forEach(node=>{const id=node.getAttribute('data-video-widget-id'),widget=(widgets||[]).find(item=>String(item.id)===String(id)),p=widget&&props(widget),list=p&&Array.isArray(p.playlist)?p.playlist:[];if(!list.length)return;let index=0,waitTimer=null;const advance=()=>{const current=list[index]||{},wait=videoWaitAfterSeconds(current.wait_after);const go=()=>{waitTimer=null;index=(index+1)%list.length;node.src=cachedAssetUrl(String(list[index].url||''));if(typeof node.load==='function')node.load();const result=typeof node.play==='function'?node.play():null;if(result&&typeof result.catch==='function')result.catch(()=>{});};if(wait>0)waitTimer=setTimeout(go,Math.round(wait*1000));else go();};node.src=cachedAssetUrl(String(list[0].url||''));node.loop=list.length===1&&p.loop!==false&&!videoWaitAfterHasDelay(list[0]&&list[0].wait_after);node.onended=list.length>1||(list.length===1&&p.loop!==false&&videoWaitAfterHasDelay(list[0]&&list[0].wait_after))?advance:null;node.onerror=list.length>1?advance:null;});}
async function renderWidget(w){const t=normWidgetType(w),p=Object.assign({_widget_type:t},props(w));if(CACHED_INTERACTIVE_TYPES[t]){const rt=cachedRuntime();if(rt)return rt.buildWidgetHTML(Object.assign({},w,{widget_type:t}));}if(t==='sound'||t==='music')return `<div class="widget" data-cached-audio-widget-id="${esc(w.id||'')}" style="display:none" aria-hidden="true"></div>`;if(t==='weather')await loadWeather(p);else if(t==='calendar')await loadCalendar(p,w._layout_id||'',w.id);else if(t==='traffic')await loadTraffic(p,w.id);let inner='';
 if((t==='weather'||t==='calendar'||t==='traffic')&&Array.isArray(p.template_elements)&&p.template_elements.length) inner=templateHtml(Object.assign({},w,{props:p}));
 else if(t==='text') inner=`<div style="width:100%;height:100%;display:flex;align-items:${p.valign||'center'};justify-content:${p.align==='left'?'flex-start':p.align==='right'?'flex-end':'center'};color:${p.color||'#fff'};font-family:${cachedFontFamily(p)};font-size:${cachedResponsiveFontSize(Number(p.font_size||p.fontSize||24))};text-align:${p.align||'center'};">${esc(p.content||p.text||'Text')}</div>`;
 else if(t==='countdown') { const target=p.countdown_mode==='duration' ? Date.now() + Math.max(1,Number(p.duration_value||1))*({seconds:1000,minutes:60000,hours:3600000,days:86400000}[p.duration_unit||'minutes']||60000) : new Date(p.targetDate||'').getTime(); const diff=Math.max(0,target-Date.now()); const d=Math.floor(diff/86400000),h=Math.floor(diff%86400000/3600000),m=Math.floor(diff%3600000/60000),s=Math.floor(diff%60000/1000); const text=Number.isFinite(target)&&target>0?(d?d+'d '+h+'h':h?h+'h '+m+'m':m?m+'m '+s+'s':s+'s'):(p.expiry_text||'Choose a date and time'); inner=`<div style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;color:${p.color||'#fff'};font-family:${cachedFontFamily(p)};text-align:center;overflow:hidden;"><div style="font-size:${cachedResponsiveFontSize(countdownFontSize(p))};font-weight:800;line-height:1;white-space:nowrap;">${esc(text)}</div></div>`; }
 else if(t==='video') { const list=Array.isArray(p.playlist)&&p.playlist.length?p.playlist:(p.url?[{url:p.url}]:[]),u=String((list[0]||{}).url||''); const fit=['cover','contain','fill','none','scale-down'].includes(p.fit)?p.fit:'cover'; inner=`<video data-video-widget-id="${esc(w.id||'')}" src="${esc(cachedAssetUrl(u))}" autoplay playsinline preload="auto" ${p.loop !== false && list.length === 1 ? 'loop' : ''} ${p.muted||p.mute?'muted':''} style="width:100%;height:100%;object-fit:${fit};background:#000;"></video>`;}
 else if(t==='image') { const list=Array.isArray(p.playlist)&&p.playlist.length?p.playlist:(p.url?[{url:p.url}]:[]),u=String((list[0]||{}).url||''); const fit=['cover','contain','fill','none','scale-down'].includes(p.fit)?p.fit:'cover'; const imageRadius=cachedCornerRadiusCss(p),imageClip=cachedCornerRadiusClipCss(p); inner=`<img data-image-widget-id="${esc(w.id||'')}" src="${esc(cachedAssetUrl(u))}" alt="${esc(p.alt||'')}" style="width:100%;height:100%;object-fit:${fit};border-radius:${imageRadius};clip-path:${imageClip};-webkit-clip-path:${imageClip};">`; }
 else if(t==='camera') { if(p.addon_camera||p.addon_camera_error||w._addon_type==='rtsp-stream'||p._addon_type==='rtsp-stream'){inner=`<div data-camera-offline="${esc(w.id||'')}" style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;background:#020617;color:#94a3b8;font:600 16px system-ui,sans-serif;text-align:center;">Camera available in the live player</div>`;}else{const cameraFilter=cachedCameraFilterName(p.filter);const facing=['user','environment','left','right'].includes(p.facing_mode)?p.facing_mode:'environment';if(p.capture_enabled===true) inner=`<div style="position:relative;width:100%;height:100%;background:#020617;color:#cbd5e1;"><video data-camera-widget-id="${esc(w.id||'')}" data-camera-filter="${cameraFilter}" autoplay playsinline muted style="width:100%;height:100%;object-fit:cover;background:#020617;filter:${cachedCameraFilterCss(cameraFilter)};"></video>${cachedCameraFilterOverlay(cameraFilter,w.id)}<span style="position:absolute;left:.5rem;bottom:.5rem;padding:.2rem .45rem;border-radius:.25rem;background:rgba(2,6,23,.75);font:600 12px system-ui;">Camera · ${esc(facing)}</span></div>`;else inner=`<div data-camera-widget-id="${esc(w.id||'')}" style="width:100%;height:100%;display:grid;place-items:center;border:1px dashed #334155;background:#020617;color:#94a3b8;font:600 14px system-ui;text-align:center;">📷 Camera preview<br><small style="font-weight:400;">capture disabled</small></div>`;}}
 else if(t==='video') { const list=Array.isArray(p.playlist)&&p.playlist.length?p.playlist:(p.url?[{url:p.url}]:[]), u=String((list[0]||{}).url||''); if(isYouTubeUrl(u)){ inner=`<iframe src="${esc(youtubeEmbedUrl(u,Object.assign({},p,{muted:true})))}" allow="autoplay; encrypted-media; picture-in-picture" allowfullscreen style="width:100%;height:100%;border:0;background:#000;"></iframe>`; } else { const fit=['cover','contain','fill','none','scale-down'].includes(p.fit)?p.fit:'cover'; inner=`<video src="${esc(cachedAssetUrl(u))}" autoplay playsinline preload="auto" ${p.loop !== false && list.length === 1 ? 'loop' : ''} ${p.muted||p.mute?'muted':''} style="width:100%;height:100%;object-fit:${fit};background:#000;"></video>`; } }
 else if(t==='clock') inner=`<div class="clock" data-clock data-clock-format="${esc(cachedClockFormat(p))}" style="white-space:nowrap;color:${p.color||'#fff'};font-family:${cachedFontFamily(p)};font-size:${cachedResponsiveFontSize(Number(p.font_size||p.fontSize||48))}"></div>`;
 else if(t==='datetime'||t==='date') inner=`<div class="date" data-date data-date-format="${esc(p.format||'dddd, MMMM D')}" style="color:${p.color||'#fff'};font-family:${cachedFontFamily(p)};font-size:${cachedResponsiveFontSize(Number(p.font_size||p.fontSize||36))}"></div>`;
 else if(t==='traffic'){const all=cachedTrafficEvents(p),key=p.traffic_variable||'traffic_summary',events=key==='traffic_crashes_closures'?all.filter(e=>{const kind=cachedTrafficKind(e);return kind.includes('crash')||kind.includes('closure');}):all,limit=Math.max(1,Math.min(10,Number(p.max_events)||3)),summary=events.length||p.hide_if_empty===false?cachedTrafficVariableText(p,key):'',rows=events.slice(0,limit).map(e=>`<div style="padding:.35rem 0;border-bottom:1px solid rgba(148,163,184,.25);"><b>${esc(e.category||'Event')}</b> · ${esc(e.road||'Road')} ${esc(e.direction||'')}<br><small>${esc(e.description||'')}</small></div>`).join(''),body=rows||(p._traffic_data&&p._traffic_data.available===false?'Traffic data unavailable':p.hide_if_empty===false?'<div>No active traffic events</div>':'');inner=`<div style="width:100%;height:100%;box-sizing:border-box;overflow:hidden;padding:.6rem;color:#fff;background:rgba(30,41,59,.55);font-family:system-ui,sans-serif;"><div style="font-weight:700;">🚧 ${esc(p.area_label||'Traffic')}</div>${summary?`<div style="font-size:1.15em;font-weight:700;margin-top:.35rem;">${esc(summary)}</div>`:''}<div style="font-size:.85em;margin-top:.4rem;">${body}</div>${cachedOfflineNote(p._traffic_data)}</div>`;}
 else if(t==='rectangle') {const shapeMode=String(p.shape_mode||'rectangle'),radius=shapeMode==='circle'?'50%':(shapeMode==='pill'?'999px':cachedCornerRadiusCss(p)); inner=`<div style="width:100%;height:100%;background:${p.color||'#e94560'};opacity:${cachedOpacity(p.opacity)};border-radius:${radius};"></div>`;}
 else if(t==='webpage') inner=`<iframe src="${esc(p.url||'about:blank')}" style="width:100%;height:100%;border:0;"></iframe>`;
 else if(t==='weather') inner=cachedClassicWeather(p);
 else if(t==='calendar') inner=`<div style="width:100%;height:100%;display:grid;place-items:center;color:${p.color||'#fff'};font-size:4rem;">${esc(p.label||'Calendar')}</div>`;
 else inner=`<div style="width:100%;height:100%;display:grid;place-items:center;border:1px dashed #334155;color:#94a3b8;">${esc(t||'widget')}</div>`;
 if(t==='countdown'){const mode=p.countdown_mode==='duration'?'duration':'date',started=Date.now(),durationValue=Math.max(1,Number(p.duration_value||1)),durationUnit=p.duration_unit||'minutes',target=p.targetDate||'',fake={getAttribute:(name)=>({'data-countdown-mode':mode,'data-countdown-duration-value':durationValue,'data-countdown-duration-unit':durationUnit,'data-countdown-started-at':started,'data-countdown-target-date':target,'data-countdown-expiry-text':p.expiry_text||'Time\u2019s up!','data-countdown-invalid-text':'Choose a date and time'}[name]||'')},text=countdownText(fake,started);inner=`<div data-countdown-widget data-countdown-mode="${esc(mode)}" data-countdown-duration-value="${durationValue}" data-countdown-duration-unit="${esc(durationUnit)}" data-countdown-started-at="${started}" data-countdown-target-date="${esc(target)}" data-countdown-expiry-text="${esc(p.expiry_text||'Time\u2019s up!')}" style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;color:${p.color||'#fff'};font-family:${cachedFontFamily(p)};text-align:center;overflow:hidden;"><div class="countdown-value" style="font-size:${cachedResponsiveFontSize(countdownFontSize(p))};font-weight:800;line-height:1;white-space:nowrap;">${esc(text)}</div></div>`;}
 const outputWidget=w;
 return `<div class="widget" style="${styleFor(outputWidget)}">${inner}</div>`;}
const cachedAudio={};
function cachedAudioHash(w){const p=props(w),pl=Array.isArray(p.playlist)?p.playlist.map(t=>(t&&t.name)+':'+(t&&t.url)).join('|'):'';return [p.priority||10,p.volume!==undefined?p.volume:0.7,p.shuffle?'1':'0',p.replay===false?'0':'1',p.trigger_mode||'auto',pl].join(';');}
function cachedShuffle(list){const a=list.slice();for(let i=a.length-1;i>0;i--){const j=Math.floor(Math.random()*(i+1));[a[i],a[j]]=[a[j],a[i]];}return a;}
function cachedPlayTrack(st){if(!st.playlist.length)return;const track=st.playlist[st.index]||{};st.audio.src=cachedAssetUrl(track.url||'');const pr=st.audio.play();if(pr&&pr.catch)pr.catch(()=>{});}
function initCachedAudioWidgets(widgets){const seen={};(widgets||[]).forEach(w=>{const t=normWidgetType(w);if(t!=='sound'&&t!=='music')return;const p=props(w),list=Array.isArray(p.playlist)?p.playlist.filter(x=>x&&x.url):[];if(!list.length||!w.id)return;seen[w.id]=1;const hash=cachedAudioHash(w),old=cachedAudio[w.id];if(old&&old.hash===hash)return;if(old){try{old.audio.pause();old.audio.removeAttribute('src');}catch(_e){}}const audio=new Audio();audio.preload='auto';audio.loop=false;audio.volume=Math.max(0,Math.min(1,p.volume!==undefined?Number(p.volume):0.7));const st={audio,hash,props:p,original:list.slice(),playlist:p.shuffle?cachedShuffle(list):list.slice(),index:0};audio.addEventListener('ended',()=>{st.index++;if(st.index>=st.playlist.length){if(p.replay===false){audio.pause();return;}if(p.shuffle)st.playlist=cachedShuffle(st.original);st.index=0;}cachedPlayTrack(st);});audio.addEventListener('error',()=>{st.index++;if(st.index<st.playlist.length)cachedPlayTrack(st);});cachedAudio[w.id]=st;if(p.trigger_mode!=='button')cachedPlayTrack(st);});Object.keys(cachedAudio).forEach(id=>{if(!seen[id]){try{cachedAudio[id].audio.pause();cachedAudio[id].audio.removeAttribute('src');}catch(_e){}delete cachedAudio[id];}});}
function playCachedSound(id){const st=cachedAudio[id];if(!st)return;st.index=0;if(st.props&&st.props.shuffle)st.playlist=cachedShuffle(st.original);cachedPlayTrack(st);}
function cachedFormBusy(){const a=typeof document!=='undefined'?document.activeElement:null;if(a&&a.closest&&a.closest('[data-interactive-widget-id]'))return true;return Array.from(document.querySelectorAll('[data-interactive-value="value"]')).some(i=>i.value);}
function wireCachedInteractive(layout){const rt=cachedRuntime(),root=document.getElementById('player');if(!rt||!root||!(layout&&(layout.interactive||layout.data_capture)))return;const widgets=(layout.widgets||[]).map(w=>Object.assign({},w,{widget_type:normWidgetType(w)}));if(rt.bindInteractiveKeyboardRuntime)rt.bindInteractiveKeyboardRuntime(root);if(rt.bindInteractiveIdleReset)rt.bindInteractiveIdleReset(root,layout);root.querySelectorAll('.interactive-live-button').forEach(btn=>{btn.onclick=async()=>{const action=btn.dataset.interactiveAction;if(action==='play_sound'){playCachedSound(btn.dataset.interactiveSoundId);return;}if(action!=='submit_page'||btn.disabled||typeof rt.runInteractiveSubmit!=='function')return;const old=btn.textContent;btn.disabled=true;btn.textContent='Sending…';try{await rt.runInteractiveSubmit(cachedClientId,layout,widgets,root);}finally{btn.disabled=false;btn.textContent=old;}};});}
let cachedThanksShown=false;
function showCachedThanks(layout){if(cachedThanksShown||typeof location==='undefined')return;cachedThanksShown=true;let q;try{q=new URLSearchParams(location.search);}catch(_e){return;}if(q.get('thanks')===null)return;try{history.replaceState(null,'',location.pathname);}catch(_e){}const rt=cachedRuntime(),root=document.getElementById('player');if(q.get('thanks')==='1'&&rt&&rt.interactiveThankYou&&root&&layout&&layout.data_capture)rt.interactiveThankYou(root,layout.data_capture);}
function tickClocks(){const now=new Date();document.querySelectorAll('[data-clock]').forEach(e=>e.textContent=cachedClockText(now,e.getAttribute('data-clock-format')||'HH:mm'));document.querySelectorAll('[data-date]').forEach(e=>e.textContent=cachedDateText(now,e.getAttribute('data-date-format')||'dddd, MMMM D'));tickCountdowns();}
function applyOrientation(value){const v=String(value||'normal');document.body.dataset.orientation=['normal','flipped','rotated_left','rotated_right'].includes(v)?v:'normal';}
async function loadLayout(){try{const r=await fetch('/assigned-layout.json?ts='+Date.now(),{cache:'no-store'});if(!r.ok)throw new Error('no assigned layout');const txt=await readTextBounded(r,4*1024*1024);try{const c=await fetch('/api/client-config.json?ts='+Date.now(),{cache:'no-store'});if(c.ok)applyOrientation(JSON.parse(await readTextBounded(c,256*1024)).orientation);}catch(_e){}if(txt===currentHash)return;currentHash=txt;const layout=JSON.parse(txt);const layoutId=String(layout.id||layout.layout_id||'');document.documentElement.dataset.ripleyOrientation=layout.canvas_orientation==='portrait'?'portrait':'landscape';const ws=(layout.widgets||[]).map(w=>Object.assign({_layout_id:layoutId},w)).slice().sort((a,b)=>(a.z||0)-(b.z||0));const rendered=await Promise.all(ws.map(renderWidget));document.getElementById('player').innerHTML=rendered.join('')||'<div class="fallback"><div><strong>Empty Layout</strong></div></div>';tickClocks();initCachedImageWidgets(ws);initCachedVideoWidgets(ws);initCachedCameraWidgets(ws);initCachedAudioWidgets(ws);wireCachedInteractive(layout);showCachedThanks(layout);}catch(e){if(!currentHash)document.getElementById('player').innerHTML='<div class="fallback"><div><strong>Waiting for cached assigned layout</strong><span>'+esc(e.message)+'</span></div></div>';}}
setInterval(tickClocks,1000);setInterval(loadLayout,5000);setInterval(()=>{fetch('/api/live-available',{cache:'no-store'}).then(r=>r.ok?r.json():null).then(j=>{if(j&&j.available===true)window.location.replace('/');}).catch(()=>{});},30000);setInterval(()=>{if(cachedFormBusy())return;currentHash='';loadLayout().catch(()=>{});},15*60*1000);loadLayout();

// === Cursor auto-hide (3.5s default, configurable via /api/cursor-config.json) ===
let __cursorIdle = Date.now();
const __cursorShow = () => { __cursorIdle = Date.now(); document.documentElement.style.cursor = 'default'; };
['pointermove','pointerdown','pointerup','mousemove','mousedown','mouseup','touchstart','touchmove','wheel','keydown','scroll'].forEach(ev =>
  window.addEventListener(ev, __cursorShow, { capture: true, passive: true }));
let __cursorHideSecs = 3.5;
async function __cursorLoadConfig() {
  try {
    const r = await fetch('/api/cursor-config.json', { cache: 'no-store' });
    if (r.ok) { const c = JSON.parse(await readTextBounded(r, 64 * 1024)); __cursorHideSecs = Number(c.hide_secs) || 3.5; }
  } catch (e) {}
}
setInterval(() => {
  if (Date.now() - __cursorIdle > __cursorHideSecs * 1000) {
    document.documentElement.style.cursor = 'none';
  }
}, 200);
__cursorLoadConfig();
</script></body></html>'''


# Live-server redirect: when the configured Screentra Cast server is reachable, the
# kiosk browser should hit the server's /player.html so it gets the real
# widget renderers (weather/calendar/clock/iframe/...). When the server is
# unreachable, fall back to the cached PLAYER_HTML so the player still shows
# the last cached layout offline.
LIVE_PROBE_TIMEOUT_SECS = float(os.environ.get('RIPLEY_LIVE_PROBE_TIMEOUT', '0.6'))
ENABLE_LIVE_PLAYER_REDIRECT = os.environ.get('SCREENTRA_LIVE_PLAYER_REDIRECT', '').strip().lower() in ('1', 'true', 'yes')

# Keep the no-layout diagnostic page available at /no-layout.html for later
# re-enablement, but do not replace a working display with it during the
# temporary stale-assignment policy.
# The client-local admin webpage is retired. Keep the implementation in this
# source for rollback, but do not expose its routes from any renderer port.
LOCAL_ADMIN_ENABLED = False
SHOW_NO_LAYOUT_SCREEN = False


def _live_player_url() -> str | None:
    """Return the server URL the kiosk should redirect to, or None if offline."""
    server = os.environ.get('RIPLEY_SERVER_URL', '').strip()
    if not server:
        try:
            server_path = Path.home() / '.local/share/screentra-client/server'
            if server_path.exists():
                server = _read_real_file(server_path, 4096).decode('utf-8').strip()
        except Exception:
            pass
    server = server.rstrip('/')
    if not server or not (server.startswith('http://') or server.startswith('https://')):
        return None
    return server


def _client_id_from_env() -> str | None:
    cid = os.environ.get('RIPLEY_CLIENT_ID', '').strip()
    return cid or None


def _client_id_from_cache() -> str | None:
    try:
        cid_path = Path.home() / '.local/share/screentra-client/client-id'
        if cid_path.exists():
            v = _read_real_file(cid_path, 4096).decode('utf-8').strip()
            return v or None
    except Exception:
        pass
    return None


def _connector_for_display_index(display_index: int) -> str | None:
    """Return the connector name (e.g. 'DP-2') for a given display_index.

    Sources (tried in order):
      1. The display-governance mapping in config.json.
      2. /sys/class/drm (live kernel enumeration, fallback if config.json
         is missing or stale).
    Returns None when no physical connector matches.
    """
    try:
        gov_path = Path.home() / '.local/share/screentra-client/config.json'
        if gov_path.exists():
            cfg = _read_json_file(gov_path, {})
            for d in (cfg.get('last_detected_displays') or []):
                if int(d.get('display_index', -1)) == int(display_index):
                    con = d.get('connector')
                    if con and con != 'virtual-0':
                        return con
    except Exception:
        pass
    try:
        sysfs_root = Path('/sys/class/drm')
        if sysfs_root.is_dir():
            cards = []
            for d in sorted(sysfs_root.iterdir()):
                if d.name.startswith('card') and '-' in d.name:
                    status_path = d / 'status'
                    if not status_path.exists():
                        continue
                    if _read_bounded_path(status_path, 64).strip() != 'connected':
                        continue
                    mode_path = d / 'modes'
                    if mode_path.exists():
                        cards.append(d.name)
            cards.sort()
            if 0 <= display_index < len(cards):
                # card0-DP-2 → 'DP-2'
                name = cards[display_index]
                if '-' in name and name.split('-', 1)[1].startswith('card') is False:
                    return name.split('-', 1)[1]
                return name
    except Exception:
        return None
    return None


def _server_reachable(server_url: str, timeout: float) -> bool:
    """Probe the server with a short HTTPS GET on /api/version. Cheap and fast."""
    import ssl as _ssl
    import socket as _socket
    import urllib.request as _ur
    from urllib.parse import urlparse as _urlparse
    try:
        u = _urlparse(server_url)
        host = u.hostname
        port = u.port or (443 if u.scheme == 'https' else 80)
        path = u.path.rstrip('/') + '/api/version'
        # Cheap TCP reachability check first
        try:
            with _socket.create_connection((host, port), timeout=timeout):
                pass
        except Exception:
            return False
        ctx = None
        if u.scheme == 'https':
            ca_candidates = []
            env_ca = os.environ.get('RIPLEY_CA_CERT')
            if env_ca:
                ca_candidates.append(Path(env_ca))
            ca_candidates.append(Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt')
            for cafile in ca_candidates:
                if cafile.exists():
                    try:
                        ctx = _ssl.create_default_context(cafile=str(cafile))
                        break
                    except Exception:
                        ctx = None
            # No CA available: fail closed and keep the cached fallback page.
            if ctx is None:
                return False
        req = _ur.Request((u.scheme + '://' + (host if not u.port else f'{host}:{port}') + path), method='GET')
        with _ur.urlopen(req, timeout=timeout, context=ctx) as r:
            return 200 <= r.status < 500
    except _ur.HTTPError as exc:
        # /api/version is authenticated; a 401 still proves the server and
        # pinned TLS connection are reachable, so let the caller continue to
        # the client-token capability exchange.
        return 200 <= exc.code < 500
    except Exception:
        return False


def _client_auth_token(cache_dir: Path) -> str:
    try:
        return _read_real_file(cache_dir.parent / 'client-auth-token', 4096).decode('utf-8').strip()
    except Exception:
        return ''


def _heartbeat_has_live_assignment(cache_dir: Path) -> bool:
    """Allow live-player redirect only after a recent valid assignment sync."""
    try:
        status = _read_json_file(cache_dir / 'last-heartbeat.json', {})
        return status.get('connection') == 'online' and bool(status.get('assigned_layout_id'))
    except Exception:
        return False


def _fetch_player_capability(server_url: str, client_id: str, display_index: int, cache_dir: Path) -> str | None:
    """Exchange the local client credential for a short-lived browser token."""
    token = _client_auth_token(cache_dir)
    if not token:
        return None
    import ssl as _ssl
    import urllib.request as _ur
    try:
        parsed = urllib.parse.urlparse(server_url)
        if parsed.scheme not in ('http', 'https') or not parsed.hostname:
            return None
        base = server_url.rstrip('/')
        endpoint = f'{base}/api/clients/{urllib.parse.quote(client_id, safe="")}/player-capability/{display_index}'
        req = _ur.Request(endpoint, headers={'X-SCREENTRA-CLIENT-TOKEN': token}, method='GET')
        ctx = None
        if parsed.scheme == 'https':
            for cafile in (
                os.environ.get('RIPLEY_CA_CERT', ''),
                str(Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt'),
            ):
                if cafile and Path(cafile).exists():
                    try:
                        ctx = _ssl.create_default_context(cafile=cafile)
                        break
                    except Exception:
                        pass
            if ctx is None:
                return None
        with _ur.urlopen(req, timeout=LIVE_PROBE_TIMEOUT_SECS, context=ctx) as response:
            raw = response.read(32 * 1024 + 1)
            if len(raw) > 32 * 1024:
                return None
        value = json.loads(raw.decode('utf-8')).get('capability')
        return value if isinstance(value, str) and 64 <= len(value) <= 16 * 1024 else None
    except Exception:
        return None


def _live_player_redirect_html(server_url: str, display_index: int, connector: str | None = None, client_id: str | None = None, capability: str | None = None, renderer_url: str | None = None) -> str:
    """Return a redirect to the live server for a physical connector."""
    if not connector or connector == 'virtual-0':
        raise ValueError('physical display connector is required')
    safe_server = server_url.replace('"', '%22')
    target = f'{safe_server.rstrip("/")}/player.html?display={urllib.parse.quote(connector)}'
    if client_id:
        target += f'&client_id={urllib.parse.quote(client_id, safe="")}'
    if capability:
        target += f'#player_capability={urllib.parse.quote(capability, safe="")}'
        if renderer_url:
            target += f'&renderer_url={urllib.parse.quote(renderer_url, safe="")}'
    return (
        '<!doctype html><html><head>'
        f'<meta http-equiv="refresh" content="0; url={target}">'
        f'<title>Screentra Cast Live Player</title>'
        '<style>html,body{margin:0;height:100%;background:#000;color:#94a3b8;font-family:system-ui,sans-serif;}'
        '.wrap{display:grid;place-items:center;height:100%}</style>'
        '</head><body><div class="wrap">'
        f'<div>Connecting to live player…</div>'
        f'<script>window.location.replace({json.dumps(target)});</script>'
        '</div></body></html>'
    )


# === Offline interactive forms (0.1.14) =====================================
# A form submitted while the server is unreachable is kept in a durable on-disk spool (the user's home directory on
# the root filesystem, never the Chromium tmpfs profile) and sent once the server answers again.  Each record keeps
# the client-chosen UUID (the server treats a replay as a duplicate) and the layout revision + schema version it was
# collected under.

OFFLINE_SPOOL_MAX_RECORDS = 5000
OFFLINE_SPOOL_MAX_AGE_SECONDS = 14 * 24 * 3600
OFFLINE_SPOOL_FLUSH_INTERVAL_SECONDS = 20
OFFLINE_SUBMIT_TIMEOUT_SECONDS = 6.0
MAX_OFFLINE_RECORD_BYTES = 128 * 1024
OFFLINE_PERMANENT_REJECT_STATUSES = (400, 404, 409, 410, 413, 422)


def _offline_spool_dir() -> Path:
    override = os.environ.get('RIPLEY_OFFLINE_SPOOL_DIR', '').strip()
    return Path(override) if override else Path.home() / '.local/share/screentra-client/offline-spool'


class OfflineSpool:
    """Durable, filesystem-backed queue of form records (one JSON file per record, oldest first)."""
    REJECTED_MAX = 500
    MAX_RECORD_BYTES = MAX_OFFLINE_RECORD_BYTES
    _UUID_RE = __import__('re').compile(r"[0-9a-fA-F]{8}-(?:[0-9a-fA-F]{4}-){3}[0-9a-fA-F]{12}\Z")
    _NAME_RE = __import__('re').compile(r"^(\d{13})-([0-9a-f-]{36})-\d+\.json$")

    def __init__(self, root, max_records=OFFLINE_SPOOL_MAX_RECORDS, max_age_seconds=OFFLINE_SPOOL_MAX_AGE_SECONDS, clock=time.time):
        self.root = Path(root)
        self.records_dir = self.root / 'records'
        self.rejected_dir = self.root / 'rejected'
        self.max_records = max_records
        self.max_age_seconds = max_age_seconds
        self.clock = clock
        self._last_ms = -1
        self._sequence = 0
        self._lock = threading.Lock()

    def _ensure_dirs(self):
        for directory in (self.root, self.records_dir, self.rejected_dir):
            directory.mkdir(mode=0o700, parents=True, exist_ok=True)
            os.chmod(directory, 0o700)

    @staticmethod
    def _json_bytes(value):
        return json.dumps(value, ensure_ascii=False, separators=(',', ':')).encode('utf-8')

    @staticmethod
    def _atomic_write(directory, target, data):
        fd, name = tempfile.mkstemp(prefix='.tmp-', dir=directory)
        try:
            with os.fdopen(fd, 'wb') as stream:
                stream.write(data)
                stream.flush()
                os.fchmod(stream.fileno(), 0o600)
                os.fsync(stream.fileno())
            os.replace(name, target)
            dfd = os.open(directory, os.O_RDONLY | getattr(os, 'O_DIRECTORY', 0))
            try:
                os.fsync(dfd)
            finally:
                os.close(dfd)
        finally:
            try:
                os.unlink(name)
            except FileNotFoundError:
                pass

    def _files(self):
        if not self.records_dir.is_dir():
            return []
        return sorted(p for p in self.records_dir.glob('*.json') if p.is_file())

    def _queued_time(self, path, envelope=None):
        match = self._NAME_RE.match(path.name)
        if match:
            return int(match.group(1)) / 1000.0
        try:
            envelope = envelope if envelope is not None else json.loads(path.read_text(encoding='utf-8'))
            return float(envelope['queued_at'])
        except Exception:
            return 0.0

    def _has_id(self, rid):
        return any(self.records_dir.glob(f'*-{rid}-*.json')) if self.records_dir.is_dir() else False

    def enqueue(self, record):
        if not isinstance(record, dict) or not isinstance(record.get('id'), str) or not self._UUID_RE.fullmatch(record['id']):
            raise ValueError('record id must be a UUID string')
        payload = self._json_bytes(record)
        if len(payload) > self.MAX_RECORD_BYTES:
            raise ValueError('record exceeds 128 KiB')
        rid = record['id'].lower()
        with self._lock:
            self._ensure_dirs()
            if self._has_id(rid):
                return {'status': 'duplicate', 'id': record['id'], 'pending': self.count()}
            now = float(self.clock())
            ms = max(int(now * 1000), self._last_ms + 1)
            self._last_ms = ms
            self._sequence += 1
            target = self.records_dir / f'{ms:013d}-{rid}-{self._sequence:08d}.json'
            self._atomic_write(self.records_dir, target, self._json_bytes({'record': record, 'queued_at': now, 'attempts': 0}))
            dropped = self.prune()
            return {'status': 'queued', 'id': record['id'], 'pending': self.count(), 'dropped': dropped}

    def _read_dropped(self):
        try:
            return max(0, int(json.loads((self.root / 'stats.json').read_text(encoding='utf-8')).get('dropped_total', 0)))
        except Exception:
            return 0

    def prune(self):
        self._ensure_dirs()
        cutoff = float(self.clock()) - self.max_age_seconds
        keep, dropped = [], 0
        for path in self._files():
            if self._queued_time(path) < cutoff:
                try:
                    path.unlink()
                    dropped += 1
                except FileNotFoundError:
                    pass
            else:
                keep.append(path)
        for path in keep[:max(0, len(keep) - self.max_records)]:
            try:
                path.unlink()
                dropped += 1
            except FileNotFoundError:
                pass
        if dropped:
            self._atomic_write(self.root, self.root / 'stats.json', self._json_bytes({'dropped_total': self._read_dropped() + dropped}))
        return dropped

    def pending(self, limit=None):
        result = []
        for path in self._files():
            try:
                env = json.loads(path.read_text(encoding='utf-8'))
                if not isinstance(env, dict) or not isinstance(env.get('record'), dict) or not isinstance(env['record'].get('id'), str):
                    raise ValueError('missing record id')
            except FileNotFoundError:
                continue
            except (OSError, ValueError, TypeError):
                self._ensure_dirs()
                try:
                    os.replace(path, self.rejected_dir / (path.name + '.corrupt'))
                except FileNotFoundError:
                    pass
                continue
            result.append((path, env))
            if limit is not None and len(result) >= max(0, limit):
                break
        return result

    def count(self):
        return len(self._files())

    def remove(self, path):
        try:
            Path(path).unlink()
        except FileNotFoundError:
            pass

    def reject(self, path, status, body):
        self._ensure_dirs()
        path = Path(path)
        try:
            env = json.loads(path.read_text(encoding='utf-8'))
        except (OSError, ValueError):
            env = {}
        if isinstance(body, str):
            body = body[:2000]
        env['rejected_status'] = status
        env['rejected_body'] = body
        env['rejected_at'] = float(self.clock())
        self._atomic_write(self.rejected_dir, self.rejected_dir / path.name, self._json_bytes(env))
        self.remove(path)
        rejected = sorted(p for p in self.rejected_dir.iterdir() if p.is_file())
        for old in rejected[:max(0, len(rejected) - self.REJECTED_MAX)]:
            try:
                old.unlink()
            except FileNotFoundError:
                pass

    def stats(self):
        files = self._files()
        times = [self._queued_time(p) for p in files]
        rejected = sum(1 for p in self.rejected_dir.iterdir() if p.is_file()) if self.rejected_dir.is_dir() else 0
        return {'pending': len(files), 'oldest_queued_at': min(times) if times else None, 'rejected': rejected,
                'dropped_total': self._read_dropped(), 'max_records': self.max_records, 'max_age_seconds': self.max_age_seconds}

    def flush(self, send, max_batch=200):
        """send(record) -> (status or None, body).  Stops at the first transient failure; never raises for send()."""
        if not self._files():
            return {'sent': 0, 'duplicates': 0, 'rejected': 0, 'deferred': 0, 'remaining': 0, 'stopped_reason': None}
        self._ensure_dirs()
        import fcntl as _fcntl
        with open(self.root / '.flush.lock', 'a+b') as lock:
            try:
                _fcntl.flock(lock.fileno(), _fcntl.LOCK_EX | _fcntl.LOCK_NB)
            except BlockingIOError:
                return {'sent': 0, 'duplicates': 0, 'rejected': 0, 'deferred': 0, 'remaining': self.count(), 'stopped_reason': 'locked'}
            sent = duplicates = rejected = deferred = 0
            reason = None
            for path, env in self.pending(max_batch):
                try:
                    status, body = send(env['record'])
                except Exception:
                    status, body = None, None
                if status in (200, 201):
                    self.remove(path)
                    sent += 1
                    if isinstance(body, dict) and body.get('status') == 'duplicate':
                        duplicates += 1
                elif status in OFFLINE_PERMANENT_REJECT_STATUSES:
                    self.reject(path, status, body)
                    rejected += 1
                else:
                    deferred, reason = 1, ('network_error' if status is None else f'http_{status}')
                    break
            return {'sent': sent, 'duplicates': duplicates, 'rejected': rejected, 'deferred': deferred,
                    'remaining': self.count(), 'stopped_reason': reason}


def _offline_spool() -> OfflineSpool:
    spool = getattr(_offline_spool, '_instance', None)
    root = _offline_spool_dir()
    if spool is None or spool.root != root:
        spool = OfflineSpool(root)
        _offline_spool._instance = spool
    return spool


def _server_tls_context(server_url: str):
    """TLS context pinned to the Screentra Cast CA (None for loopback http). Raises when https has no CA."""
    parsed = urllib.parse.urlparse(server_url)
    if parsed.scheme == 'http':
        if parsed.hostname not in ('127.0.0.1', 'localhost', '::1'):
            raise ValueError('non-loopback server URLs must use HTTPS')
        return None
    if parsed.scheme != 'https' or not parsed.hostname:
        raise ValueError('invalid server URL')
    for cafile in (os.environ.get('RIPLEY_CA_CERT', ''), str(Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt')):
        if cafile and Path(cafile).is_file():
            return ssl.create_default_context(cafile=cafile)
    raise ValueError('Screentra Cast CA certificate is unavailable')


def _cached_display_layout(cache_dir: Path, display_index: int) -> dict:
    target = cache_dir / f'assigned-layout-display-{display_index}.json'
    if display_index == 0 and not target.exists():
        target = cache_dir / 'assigned-layout.json'
    layout = _read_json_file(target, {}) if target.exists() else {}
    return layout if isinstance(layout, dict) else {}


def _active_layout_revision(cache_dir: Path, display_index: int, layout_id: str):
    """The published revision the heartbeat cached for this display, when it is for this layout."""
    try:
        display = _read_json_file(cache_dir / f'display-{display_index}.json', {})
        value = display.get('active_layout_revision')
        if display.get('active_layout_id') not in (None, '', layout_id):
            return None
        return int(value) if value is not None and int(value) >= 0 else None
    except Exception:
        return None


def _layout_with_capture_pin(layout: dict, cache_dir: Path, display_index: int) -> dict:
    """Give the cached layout's data_capture the revision pin the live player gets from the server."""
    capture = layout.get('data_capture') if isinstance(layout, dict) else None
    if isinstance(capture, dict) and capture.get('layout_revision') is None:
        revision = _active_layout_revision(cache_dir, display_index, str(layout.get('id') or ''))
        if revision is not None:
            layout = dict(layout, data_capture=dict(capture, layout_revision=revision))
    return layout


def _normalize_offline_record(payload, client_id: str, display_index: int, cache_dir: Path) -> dict:
    """Validate a submitted record and pin client, display, layout revision and schema version."""
    if not isinstance(payload, dict):
        raise ValueError('record must be an object')
    rid = payload.get('id')
    if not isinstance(rid, str) or not OfflineSpool._UUID_RE.fullmatch(rid):
        raise ValueError('id must be a UUID')
    layout_id = payload.get('layout_id')
    if not isinstance(layout_id, str) or not 1 <= len(layout_id) <= 128 or any(ord(c) < 32 for c in layout_id):
        raise ValueError('invalid layout_id')
    values = payload.get('values')
    if not isinstance(values, dict) or len(values) > 500:
        raise ValueError('values must be an object')
    record = {'id': rid, 'client_id': client_id or str(payload.get('client_id') or ''), 'display_index': display_index,
              'layout_id': layout_id, 'values': values}
    layout = _cached_display_layout(cache_dir, display_index)
    capture = layout.get('data_capture') if str(layout.get('id') or '') == layout_id and isinstance(layout.get('data_capture'), dict) else {}
    revision = payload.get('layout_revision')
    if not isinstance(revision, int) or isinstance(revision, bool) or revision < 0:
        revision = capture.get('layout_revision') if isinstance(capture.get('layout_revision'), int) else (
            _active_layout_revision(cache_dir, display_index, layout_id) if capture else None)
    if revision is not None:
        record['layout_revision'] = revision
    schema = payload.get('schema_version')
    if not isinstance(schema, int) or isinstance(schema, bool):
        schema = capture.get('schema_version') if isinstance(capture.get('schema_version'), int) else None
    if schema is not None:
        record['schema_version'] = schema
    collected = payload.get('collected_at')
    record['collected_at'] = collected if isinstance(collected, str) and len(collected) <= 64 else _iso_now()
    if payload.get('consent') is True:
        record['consent'] = True
    session = payload.get('session_id')
    if isinstance(session, str) and len(session) <= 64:
        record['session_id'] = session
    if len(OfflineSpool._json_bytes(record)) > MAX_OFFLINE_RECORD_BYTES:
        raise ValueError('record too large')
    return record


class _CapabilityCache:
    """Short-lived player capabilities per display index for the spool flush (a fresh one per flush pass)."""
    def __init__(self):
        self._tokens = {}
        self._lock = threading.Lock()

    def get(self, server_url, client_id, display_index, cache_dir, fresh=False):
        with self._lock:
            entry = self._tokens.get(display_index)
            if entry and not fresh and time.monotonic() - entry[1] < 600:
                return entry[0]
        token = _fetch_player_capability(server_url, client_id, display_index, cache_dir)
        with self._lock:
            if token:
                self._tokens[display_index] = (token, time.monotonic())
            else:
                self._tokens.pop(display_index, None)
        return token

    def forget(self, display_index):
        with self._lock:
            self._tokens.pop(display_index, None)


_SPOOL_CAPABILITIES = _CapabilityCache()


def _post_record(server_url: str, record: dict, capability: str, timeout: float):
    """POST one record; returns (status or None for a network failure, parsed body)."""
    try:
        ctx = _server_tls_context(server_url)
        req = urllib.request.Request(server_url.rstrip('/') + '/api/data/submit', data=json.dumps(record).encode('utf-8'), method='POST',
                                     headers={'Content-Type': 'application/json', 'X-SCREENTRA-PLAYER-CAPABILITY': capability})
        kw = {'timeout': timeout}
        if ctx is not None:
            kw['context'] = ctx
        with urllib.request.urlopen(req, **kw) as response:
            raw = response.read(64 * 1024 + 1)
            status = response.status
    except urllib.error.HTTPError as exc:
        try:
            raw = exc.read(64 * 1024 + 1)
        except Exception:
            raw = b''
        status = exc.code
    except Exception:
        return None, None
    try:
        body = json.loads(raw[:64 * 1024].decode('utf-8')) if raw else {}
    except Exception:
        body = raw[:2000].decode('utf-8', 'replace')
    return status, body


def _send_record(server_url: str, client_id: str, record: dict, cache_dir: Path, timeout: float = OFFLINE_SUBMIT_TIMEOUT_SECONDS, fresh: bool = False):
    """Send a record with a player capability for its display; on 401 fetch a fresh capability once."""
    index = record.get('display_index') if isinstance(record.get('display_index'), int) else 0
    capability = _SPOOL_CAPABILITIES.get(server_url, client_id, index, cache_dir, fresh=fresh)
    if not capability:
        return None, {'error': 'player capability unavailable'}
    status, body = _post_record(server_url, record, capability, timeout)
    if status == 401:
        _SPOOL_CAPABILITIES.forget(index)
        capability = _SPOOL_CAPABILITIES.get(server_url, client_id, index, cache_dir, fresh=True)
        if capability:
            status, body = _post_record(server_url, record, capability, timeout)
    return status, body


def _accept_offline_record(payload, cache_dir: Path, display_index: int):
    """Handle a form record from a page on this player.  Returns (http status, response body)."""
    client_id = _client_id_from_env() or _client_id_from_cache() or ''
    record = _normalize_offline_record(payload, client_id, display_index, cache_dir)
    spool = _offline_spool()
    server = _live_player_url()
    # Online with nothing older waiting: submit straight away so validation errors reach the form.
    if server and client_id and spool.count() == 0 and _server_reachable(server, LIVE_PROBE_TIMEOUT_SECS):
        status, body = _send_record(server, client_id, record, cache_dir, fresh=False)
        if status in (200, 201):
            return 200, body if isinstance(body, dict) else {'status': 'saved', 'id': record['id']}
        if status in OFFLINE_PERMANENT_REJECT_STATUSES:
            return status, body if isinstance(body, dict) else {'error': str(body or 'rejected')}
    result = spool.enqueue(record)
    _offline_flush_wakeup.set()
    print(f"offline spool: {result['status']} record {record['id']} (pending {result.get('pending')})", flush=True)
    return 200, {'status': 'queued', 'id': record['id'], 'pending': result.get('pending'), 'offline': True}


_offline_flush_wakeup = threading.Event()


def _offline_flush_once(cache_dir: Path) -> dict | None:
    spool = _offline_spool()
    if spool.count() == 0:
        return None
    server = _live_player_url()
    client_id = _client_id_from_env() or _client_id_from_cache() or ''
    if not server or not client_id or not _server_reachable(server, LIVE_PROBE_TIMEOUT_SECS):
        return {'stopped_reason': 'offline', 'remaining': spool.count()}
    fresh_indexes = set()

    def send(record):
        index = record.get('display_index') if isinstance(record.get('display_index'), int) else 0
        fresh = index not in fresh_indexes
        fresh_indexes.add(index)
        return _send_record(server, client_id, record, cache_dir, fresh=fresh)

    result = spool.flush(send)
    if result.get('sent') or result.get('rejected'):
        print(f"offline spool flush: {json.dumps(result, sort_keys=True)}", flush=True)
    return result


def _offline_flush_loop(cache_dir: Path) -> None:
    time.sleep(5)
    while True:
        try:
            result = _offline_flush_once(cache_dir)
            # A full batch went through: continue at once with the next batch.
            if result and result.get('sent', 0) + result.get('rejected', 0) >= 200 and result.get('remaining'):
                continue
        except Exception as exc:
            print(f'offline spool flush failed: {_bound_text(str(exc), MAX_ERROR_BYTES)}', flush=True)
        _offline_flush_wakeup.wait(OFFLINE_SPOOL_FLUSH_INTERVAL_SECONDS)
        _offline_flush_wakeup.clear()


OFFLINE_HANDOFF_HTML = r'''<!doctype html><html><head><meta charset="utf-8"><title>Saving…</title>
<style>html,body{margin:0;height:100%;background:#000;color:#94a3b8;font-family:system-ui,sans-serif}.wrap{display:grid;place-items:center;height:100%}</style>
</head><body><div class="wrap">Saving…</div><script>
(async function(){
  var raw=null;
  try{raw=new URLSearchParams(location.hash.slice(1)).get('record');}catch(_e){}
  try{history.replaceState(null,'','/offline-handoff');}catch(_e){}
  var ok=false;
  if(raw){for(var i=0;i<3&&!ok;i++){try{var r=await fetch('/api/offline/handoff',{method:'POST',headers:{'Content-Type':'application/json'},body:raw,cache:'no-store'});ok=r.ok;}catch(_e){}if(!ok)await new Promise(function(res){setTimeout(res,400);});}}
  location.replace('/cached?thanks='+(ok?'1':'0'));
})();
</script></body></html>'''


# === Cached copy of the server's player runtime =============================
# The cached page renders interactive widgets with the server's own player.js (embed mode), so offline forms look
# and validate exactly like the live ones.  The file is refreshed while the server is reachable.

PLAYER_RUNTIME_REFRESH_SECONDS = 15 * 60
MAX_PLAYER_RUNTIME_BYTES = 4 * 1024 * 1024
PLAYER_RUNTIME_MARKERS = ('function buildWidgetHTML', 'SCREENTRA_PLAYER_EMBED', 'function runInteractiveSubmit')


def _player_runtime_path(cache_dir: Path) -> Path:
    return cache_dir / 'runtime' / 'player.js'


def _refresh_player_runtime(cache_dir: Path, server_url: str | None = None) -> bool:
    server_url = server_url or _live_player_url()
    if not server_url:
        return False
    try:
        ctx = _server_tls_context(server_url)
        kw = {'timeout': 10}
        if ctx is not None:
            kw['context'] = ctx
        with urllib.request.urlopen(urllib.request.Request(server_url.rstrip('/') + '/js/player.js', method='GET'), **kw) as response:
            raw = response.read(MAX_PLAYER_RUNTIME_BYTES + 1)
        if len(raw) > MAX_PLAYER_RUNTIME_BYTES:
            return False
        text = raw.decode('utf-8')
        if not all(marker in text for marker in PLAYER_RUNTIME_MARKERS):
            return False
        target = _player_runtime_path(cache_dir)
        target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        try:
            if target.read_bytes() == raw:
                return True
        except FileNotFoundError:
            pass
        _atomic_write_bytes(target, raw)
        return True
    except Exception:
        return False


def _atomic_write_bytes(target: Path, data: bytes) -> None:
    fd, name = tempfile.mkstemp(prefix='.tmp-', dir=target.parent)
    try:
        with os.fdopen(fd, 'wb') as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        os.chmod(name, 0o644)
        os.replace(name, target)
    finally:
        try:
            os.unlink(name)
        except FileNotFoundError:
            pass


def _player_runtime_embed_js(cache_dir: Path) -> str | None:
    """The cached runtime wrapped in its own function scope so it cannot clash with the cached page's globals."""
    try:
        text = _read_real_file(_player_runtime_path(cache_dir), MAX_PLAYER_RUNTIME_BYTES).decode('utf-8')
    except Exception:
        return None
    if not all(marker in text for marker in PLAYER_RUNTIME_MARKERS):
        return None
    return 'window.SCREENTRA_PLAYER_EMBED=true;\n(function(){\n' + text + '\n})();\n'


def _player_runtime_loop(cache_dir: Path) -> None:
    time.sleep(3)
    while True:
        server = _live_player_url()
        if server and _server_reachable(server, LIVE_PROBE_TIMEOUT_SECS):
            _refresh_player_runtime(cache_dir, server)
        time.sleep(PLAYER_RUNTIME_REFRESH_SECONDS)


# === Capability hand-over without the URL ===================================
_BOOT_POST_SUPPORT = {}
BOOT_POST_MARKER = 'name="screentra-player-boot" content="post"'


def _server_supports_boot_post(server_url: str) -> bool:
    """True when the server's /player.html accepts the capability as a POSTed form field (cached 10 minutes)."""
    cached = _BOOT_POST_SUPPORT.get(server_url)
    if cached and time.monotonic() - cached[1] < 600:
        return cached[0]
    supported = False
    try:
        ctx = _server_tls_context(server_url)
        kw = {'timeout': max(LIVE_PROBE_TIMEOUT_SECS, 2.0)}
        if ctx is not None:
            kw['context'] = ctx
        with urllib.request.urlopen(urllib.request.Request(server_url.rstrip('/') + '/player.html', method='GET'), **kw) as response:
            supported = BOOT_POST_MARKER in response.read(64 * 1024).decode('utf-8', 'replace')
    except Exception:
        supported = False
    _BOOT_POST_SUPPORT[server_url] = (supported, time.monotonic())
    return supported


def _live_player_boot_post_html(server_url: str, connector: str, client_id: str | None, capability: str, renderer_url: str | None) -> str:
    """Auto-submitting form: the capability travels in the POST body and the server puts it in the page itself."""
    from html import escape as _h
    action = f'{server_url.rstrip("/")}/player.html?display={urllib.parse.quote(connector)}'
    if client_id:
        action += f'&client_id={urllib.parse.quote(client_id, safe="")}'
    fields = f'<input type="hidden" name="player_capability" value="{_h(capability, quote=True)}">'
    if renderer_url:
        fields += f'<input type="hidden" name="renderer_url" value="{_h(renderer_url, quote=True)}">'
    return (
        '<!doctype html><html><head><meta charset="utf-8"><meta name="referrer" content="no-referrer">'
        '<title>Screentra Cast Live Player</title>'
        '<style>html,body{margin:0;height:100%;background:#000;color:#94a3b8;font-family:system-ui,sans-serif;}'
        '.wrap{display:grid;place-items:center;height:100%}</style></head><body><div class="wrap">'
        f'<form id="boot" method="post" action="{_h(action, quote=True)}">{fields}</form>'
        '<div>Connecting to live player…</div></div>'
        '<script>document.getElementById("boot").submit();</script></body></html>'
    )


def _camera_public_layout(layout: dict) -> dict:
    """Remove RTSP/RTSPS source values before serving layout JSON to Chromium.

    Phase 6 (0.1.12): servers no longer store camera URLs in layouts; this only protects a layout cached from an
    older server until the next refresh.
    """
    if not isinstance(layout, dict):
        return {}
    public = dict(layout)
    widgets = []
    for item in layout.get('widgets', []):
        if not isinstance(item, dict):
            widgets.append(item)
            continue
        widget = dict(item)
        props = widget.get('props')
        widget_type = str(widget.get('widget_type') or widget.get('type') or '').lower().replace('_', '-')
        addon_type = widget.get('_addon_type')
        if widget_type == 'camera' or addon_type == 'rtsp-stream' or (isinstance(props, dict) and props.get('_addon_type') == 'rtsp-stream'):
            if isinstance(props, dict):
                props = dict(props)
                props.pop('stream_url', None)
                widget['props'] = props
            widget.pop('stream_url', None)
        widgets.append(widget)
    public['widgets'] = widgets
    return public


_LEGACY_ADDON_CHANNELS = {
    '/api/weather/forecast': '/api/addons/screentra.weather/public/forecast',
    '/api/traffic/events': '/api/addons/screentra.traffic/public/events',
}
WEATHER_STALE_REASON = 'NOAA/NWS provider unavailable; showing cached weather'


def _legacy_channel_query(path: str, query: str) -> str:
    """The old routes' parameters as the channel takes them (weather: 4 decimals; traffic: radius 1-100)."""
    params = urllib.parse.parse_qs(query or '', keep_blank_values=False)
    lat, lon = float(params['lat'][0]), float(params['lon'][0])
    if not (math.isfinite(lat) and math.isfinite(lon) and -90 <= lat <= 90 and -180 <= lon <= 180):
        raise ValueError('coordinates out of range')
    if path == '/api/weather/forecast':
        return urllib.parse.urlencode({'lat': f'{lat:.4f}', 'lon': f'{lon:.4f}'})
    try:
        radius = float(params.get('radius_miles', ['25'])[0])
    except ValueError:
        radius = 25.0
    radius = max(1.0, min(100.0, radius if math.isfinite(radius) else 25.0))
    num = lambda v: str(int(v)) if float(v).is_integer() and abs(v) < 1e15 else repr(v)
    return urllib.parse.urlencode({'lat': num(lat), 'lon': num(lon), 'radius_miles': num(radius)})


def _unwrap_channel_answer(channel: str, body: bytes) -> bytes:
    """`{"payload": …, "stale": …}` -> the payload; a stale forecast is marked like the core did."""
    try:
        answer = json.loads(body)
    except ValueError:
        return body
    if not isinstance(answer, dict) or 'payload' not in answer:
        return body
    payload = answer['payload']
    if channel.endswith('/forecast') and answer.get('stale') and isinstance(payload, dict) and isinstance(payload.get('weather_meta'), dict):
        payload['weather_meta']['stale'] = True
        payload['weather_meta']['stale_reason'] = WEATHER_STALE_REASON
    return json.dumps(payload).encode()


LIVE_DATA_CACHE_DIRNAME = 'live-data-cache'
LIVE_DATA_CACHE_MAX_AGE_SECONDS = 14 * 24 * 3600


def _live_data_cache_key(path: str, query: str) -> str:
    """Weather/traffic answers are keyed on the canonical channel query, so the warm-up thread and the
    cached page share an entry even when they format the coordinates differently."""
    if path in _LEGACY_ADDON_CHANNELS:
        try:
            return f'{path}?{_legacy_channel_query(path, query)}'
        except Exception:
            pass
    return f'{path}?{query or ""}'


def _live_data_cache_file(cache_dir: Path, path: str, query: str) -> Path:
    key = hashlib.sha256(_live_data_cache_key(path, query).encode()).hexdigest()
    return Path(cache_dir) / LIVE_DATA_CACHE_DIRNAME / f'{key}.json'


def _store_live_data(cache_dir: Path, path: str, query: str, content_type: str, body: bytes) -> None:
    """Offline-first (0.1.13): remember the last successful weather/traffic/calendar answer on disk."""
    try:
        target = _live_data_cache_file(cache_dir, path, query)
        if not _ensure_real_directory(target.parent, create=True):
            return
        record = {'saved_at': time.time(), 'content_type': content_type, 'body': body.decode('utf-8')}
        _atomic_write_text(target, json.dumps(record))
    except Exception:
        pass


def _mark_offline_payload(path: str, body: bytes, saved_at: float) -> bytes:
    """Tag a cached answer so widgets can show a subtle "last updated" note instead of an error."""
    try:
        data = json.loads(body)
    except ValueError:
        return body
    stamp = _dt.fromtimestamp(saved_at, _tz.utc).isoformat()
    if isinstance(data, dict):
        data['offline_cache'] = {'cached': True, 'saved_at': stamp}
        if path == '/api/weather/forecast':
            meta = data.get('weather_meta') if isinstance(data.get('weather_meta'), dict) else {}
            meta = dict(meta, stale=True, stale_reason='Server unreachable; showing last update', last_updated=stamp)
            data['weather_meta'] = meta
    return json.dumps(data).encode()


def _cached_live_data(cache_dir: Path, path: str, query: str):
    try:
        target = _live_data_cache_file(cache_dir, path, query)
        record = json.loads(_read_real_file(target, MAX_DATA_PROXY_BYTES * 2))
        saved_at = float(record.get('saved_at') or 0)
        if time.time() - saved_at > LIVE_DATA_CACHE_MAX_AGE_SECONDS:
            return None
        body = str(record.get('body') or '').encode('utf-8')
        return 200, record.get('content_type') or 'application/json', _mark_offline_payload(path, body, saved_at)
    except Exception:
        return None


def _proxy_live_data_request_cached(path: str, query: str, cache_dir: Path):
    """Live answer when the server answers; otherwise the last good answer from disk (offline-first)."""
    try:
        live = _proxy_live_data_request(path, query, cache_dir)
    except Exception:
        live = None
    if live is not None and live[0] == 200:
        _store_live_data(cache_dir, path, query, live[1], live[2])
        return live
    if live is not None and live[0] == 400:
        return live
    cached = _cached_live_data(cache_dir, path, query)
    return cached if cached is not None else live


LIVE_DATA_WARM_INTERVAL_SECONDS = 60


def _js_number(value) -> str:
    v = float(value)
    return str(int(v)) if v.is_integer() and abs(v) < 1e15 else repr(v)


def _live_data_warm_requests(cache_dir: Path) -> list:
    """The weather/traffic requests the cached page would make for the layouts assigned to this client.

    While the server is up the kiosk shows the live player straight from the server, so the renderer never
    sees those requests; warming them here means the cached page has data the moment the server goes away."""
    requests = []
    seen = set()

    def visit(node, depth=0):
        if depth > 8:
            return
        if isinstance(node, list):
            for item in node[:500]:
                visit(item, depth + 1)
            return
        if not isinstance(node, dict):
            return
        kind = str(node.get('widget_type') or node.get('type') or '').lower()
        props = node.get('props') if isinstance(node.get('props'), dict) else None
        if props is not None and ('weather' in kind or 'traffic' in kind):
            try:
                lat, lon = float(props.get('lat') or 0), float(props.get('lon') or 0)
            except (TypeError, ValueError):
                lat = lon = 0.0
            if lat and lon and math.isfinite(lat) and math.isfinite(lon):
                if 'weather' in kind:
                    req = ('/api/weather/forecast', urllib.parse.urlencode({'lat': _js_number(lat), 'lon': _js_number(lon)}))
                else:
                    try:
                        radius = float(props.get('radius_miles') or 25)
                    except (TypeError, ValueError):
                        radius = 25.0
                    radius = max(1.0, min(100.0, radius if math.isfinite(radius) and radius else 25.0))
                    req = ('/api/traffic/events', urllib.parse.urlencode({'lat': _js_number(lat), 'lon': _js_number(lon), 'radius_miles': _js_number(radius)}))
                if req not in seen:
                    seen.add(req)
                    requests.append(req)
        for value in node.values():
            if isinstance(value, (list, dict)):
                visit(value, depth + 1)

    try:
        files = sorted(Path(cache_dir).glob('assigned-layout*.json'))[:16]
    except Exception:
        files = []
    for f in files:
        try:
            visit(json.loads(_read_real_file(f, 4 * 1024 * 1024)))
        except Exception:
            continue
    return requests[:32]


def _warm_live_data_cache_once(cache_dir: Path) -> int:
    live_url = _live_player_url()
    if not live_url or not _server_reachable(live_url, LIVE_PROBE_TIMEOUT_SECS):
        return 0
    stored = 0
    for path, query in _live_data_warm_requests(cache_dir):
        try:
            live = _proxy_live_data_request(path, query, cache_dir)
        except Exception:
            continue
        if live is not None and live[0] == 200:
            _store_live_data(cache_dir, path, query, live[1], live[2])
            stored += 1
    return stored


def _live_data_warm_loop(cache_dir: Path) -> None:
    time.sleep(15)
    while True:
        try:
            _warm_live_data_cache_once(cache_dir)
        except Exception:
            pass
        time.sleep(LIVE_DATA_WARM_INTERVAL_SECONDS)


def _proxy_live_data_request(path: str, query: str, cache_dir: Path):
    """Proxy safe live data APIs through the local renderer.

    RTSP layouts intentionally stay on the local cached renderer so the
    renderer can access the protected stream URL.  That renderer must still
    provide the server-backed weather and calendar APIs; relative browser
    fetches otherwise hit port 3900, where those routes do not exist.
    """
    if path not in ('/api/weather/forecast', '/api/ics-proxy', '/api/traffic/events'):
        return None
    # Phase 6 (0.1.12): the server's weather/traffic compatibility routes are gone; ask the add-ons' public
    # channels and answer the cached renderer in the old shape.
    addon_channel = _LEGACY_ADDON_CHANNELS.get(path)
    if addon_channel is not None:
        try:
            query = _legacy_channel_query(path, query)
        except ValueError:
            return 400, 'application/json', json.dumps({'error': 'invalid request'}).encode()
        path = addon_channel
    server = _live_player_url()
    if not server:
        return None
    parsed = urllib.parse.urlparse(server)
    if parsed.scheme not in ('http', 'https') or not parsed.hostname:
        return None
    endpoint = server.rstrip('/') + path
    if query:
        endpoint += '?' + query
    headers = {'Cache-Control': 'no-cache'}
    token = _client_auth_token(cache_dir)
    if token:
        headers['X-SCREENTRA-CLIENT-TOKEN'] = token
    request = urllib.request.Request(endpoint, headers=headers, method='GET')
    context = None
    if parsed.scheme == 'https':
        for cafile in (
            os.environ.get('RIPLEY_CA_CERT', ''),
            str(Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt'),
        ):
            if cafile and Path(cafile).exists():
                try:
                    context = ssl.create_default_context(cafile=cafile)
                    break
                except Exception:
                    context = None
        if context is None:
            return None
    with urllib.request.urlopen(request, timeout=20, context=context) as response:
        body = response.read(MAX_DATA_PROXY_BYTES + 1)
        if len(body) > MAX_DATA_PROXY_BYTES:
            raise ValueError('proxied data response exceeds its size limit')
        content_type = response.headers.get('Content-Type', 'application/octet-stream')
        if addon_channel is not None:
            return response.status, 'application/json', _unwrap_channel_answer(addon_channel, body)
        return response.status, content_type, body


SYNCED_FONT_FILENAME_RE = __import__('re').compile(r'^[A-Za-z0-9_-]{1,96}-[0-9]{3}\.woff2$')
SYNCED_FONT_FAMILY_RE = __import__('re').compile(r'^[A-Za-z0-9 _-]{1,96}$')


def _synced_fonts(cache_dir: Path) -> list:
    """Fonts the heartbeat mirrored from the server (fonts/manifest.json), validated for use in CSS."""
    try:
        manifest = json.loads(_read_real_file(Path(cache_dir) / 'fonts' / 'manifest.json', 512 * 1024))
    except Exception:
        return []
    out = []
    for item in (manifest.get('fonts') or [])[:200]:
        if not isinstance(item, dict):
            continue
        filename, family = str(item.get('filename') or ''), str(item.get('family') or '')
        try:
            weight = int(item.get('weight') or 400)
        except (TypeError, ValueError):
            continue
        if SYNCED_FONT_FILENAME_RE.match(filename) and SYNCED_FONT_FAMILY_RE.match(family) and 100 <= weight <= 900:
            out.append({'family': family, 'weight': weight, 'filename': filename})
    return out


def _synced_font_css(cache_dir: Path) -> str:
    return ''.join(
        "@font-face{font-family:'%s';font-style:normal;font-weight:%d;font-display:swap;src:url('/assets/synced-fonts/%s') format('woff2')}"
        % (f['family'], f['weight'], f['filename']) for f in _synced_fonts(cache_dir))


def _cached_icon_path(cache_dir: Path, path: str) -> Path:
    return Path(cache_dir) / 'icon-cache' / (hashlib.sha256(path.encode()).hexdigest() + '.svg')


def _proxy_weather_icon_asset_cached(path: str, cache_dir: Path):
    """Weather icons: live from the server when it answers, else the copy saved last time (offline-first)."""
    try:
        live = _proxy_weather_icon_asset(path, cache_dir)
    except Exception:
        live = None
    target = _cached_icon_path(cache_dir, path)
    if live is not None and live[0] == 200:
        try:
            if _ensure_real_directory(target.parent, create=True):
                _atomic_write_text(target, live[2].decode('utf-8'), 0o644)
        except Exception:
            pass
        return live
    try:
        return 200, 'image/svg+xml', _read_real_file(target, 512 * 1024)
    except Exception:
        return live


def _proxy_weather_icon_asset(path: str, cache_dir: Path):
    """Proxy only the vendored weather icon assets needed by offline playback."""
    prefix = '/assets/weather/meteocons/'
    if not path.startswith(prefix):
        return None
    relative = path[len(prefix):]
    parts = relative.split('/')
    if len(parts) != 2 or parts[0] not in ('fill', 'fill-static') or not parts[1].endswith('.svg'):
        return None
    slug = parts[1][:-4]
    if slug not in WEATHER_ICON_SLUGS:
        return None
    server = _live_player_url()
    if not server:
        return None
    parsed = urllib.parse.urlparse(server)
    if parsed.scheme not in ('http', 'https') or not parsed.hostname:
        return None
    request = urllib.request.Request(server.rstrip('/') + path, headers={'Cache-Control': 'no-cache'}, method='GET')
    context = None
    if parsed.scheme == 'https':
        for cafile in (
            os.environ.get('RIPLEY_CA_CERT', ''),
            str(Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt'),
        ):
            if cafile and Path(cafile).exists():
                try:
                    context = ssl.create_default_context(cafile=cafile)
                    break
                except Exception:
                    context = None
        if context is None:
            return None
    with urllib.request.urlopen(request, timeout=10, context=context) as response:
        body = response.read(256 * 1024 + 1)
        if len(body) > 256 * 1024:
            raise ValueError('weather icon asset exceeds its size limit')
        return response.status, response.headers.get('Content-Type', 'image/svg+xml'), body


class Handler(BaseHTTPRequestHandler):
    cache_dir = Path.home() / '.local/share/screentra-client/cache'

    def do_POST(self):
        path = unquote(self.path.split('?', 1)[0])
        if not LOCAL_ADMIN_ENABLED and (path == '/login' or path == '/login.html' or path.startswith('/api/admin')):
            return self.send_text(404, 'not found')
        if not _csrf_allows_mutation(self.headers):
            return self.send_text(403, json.dumps({'error': 'cross-origin mutation blocked'}), 'application/json')
        try:
            body = _request_body(self)
        except OverflowError:
            return self.send_text(413, json.dumps({'error': 'request body too large'}), 'application/json')
        except ValueError as exc:
            return self.send_text(400, json.dumps({'error': str(exc)}), 'application/json')
        if _mutation_requires_auth(path) and not _session_user(self.headers.get('Cookie', '')):
            return self.send_text(401, json.dumps({'error': 'auth required', **_auth_source()}), 'application/json')
        if path in ('/api/data/submit', '/api/offline/handoff'):
            # Form records from the cached page or handed over by the live page while the server was unreachable.
            try:
                payload = json.loads(body) if body and body.strip() else None
                status, response = _accept_offline_record(payload, self.cache_dir, int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0')))
            except ValueError as exc:
                return self.send_text(400, json.dumps({'error': _bound_text(str(exc), MAX_ERROR_BYTES)}), 'application/json')
            except OSError as exc:
                print(f'offline spool write failed: {_bound_text(str(exc), MAX_ERROR_BYTES)}', flush=True)
                return self.send_text(507, json.dumps({'error': 'This device could not store the form. Please try again.'}), 'application/json')
            return self.send_text(status, json.dumps(response), 'application/json')
        if path == '/api/admin/auth/login':
            try:
                payload = _parse_request_json(body) if body and body.strip() else {}
                _require_request_fields(payload, {'username', 'password'})
                username, password = _validate_login_payload(payload)
                ok, info = _check_login(username, password)
                if not ok:
                    return self.send_text(401, json.dumps({'ok': False, **info}), 'application/json')
                token = _make_session(info.get('username') or username, info.get('source') or 'fallback_default')
                data = json.dumps({'ok': True, **info}).encode()
                self.send_response(200)
                self.send_header('Content-Type', 'application/json')
                self.send_header('Content-Length', str(len(data)))
                self.send_header('Cache-Control', 'no-store')
                self.send_header('Set-Cookie', 'ripley_admin_session=' + token + '; Path=/; HttpOnly; SameSite=Lax; Max-Age=43200')
                self.end_headers(); self.wfile.write(data); return
            except Exception as e:
                return self.send_text(400, json.dumps({'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES)}), 'application/json')
        if path == '/api/admin/auth/logout':
            data = json.dumps({'ok': True}).encode()
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(data)))
            self.send_header('Cache-Control', 'no-store')
            self.send_header('Set-Cookie', 'ripley_admin_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0')
            self.end_headers(); self.wfile.write(data); return
        if _admin_requires_auth(path) and not _session_user(self.headers.get('Cookie', '')):
            return self.send_text(401, json.dumps({'error': 'auth required', **_auth_source()}), 'application/json')
        if path == '/api/touchscreen/select':
            try:
                payload = _parse_request_json(body)
                _require_request_fields(payload, {'path'})
                selected = payload.get('path')
                _validate_touch_device_path(selected)
                _ensure_real_directory(Handler.cache_dir, create=True)
                _atomic_write_text(Handler.cache_dir / 'touch-device.json', json.dumps({'path': selected}))
                # Tell the actor to restart the kiosk so the choice takes effect
                try:
                    pending = Handler.cache_dir.parent / 'pending-command.json'
                    _atomic_write_text(pending, json.dumps({
                        'action': 'restart_kiosk_display',
                        'args': {'display_index': int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0')), 'reason': 'touch-device-change'},
                        'queued_at': datetime.utcnow().isoformat() + 'Z',
                    }))
                except Exception:
                    pass
                return self.send_text(200, json.dumps({'saved': True, 'path': selected}), 'application/json')
            except Exception as e:
                return self.send_text(500, json.dumps({'error': _bound_text(str(e), MAX_ERROR_BYTES)}), 'application/json')
        if path == '/api/touch-calibration.json':
            try:
                data = _parse_request_json(body) if body and body.strip() else {}
                data.setdefault('received_at', _iso_now())
                # Tag per-display calibration results so the heartbeat
                # can attribute intermittent failures to a specific
                # screen when there are multiple on the same box.
                data.setdefault('display_index', int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0')))
                calib_path = Handler.cache_dir / 'touch-calibration.json'
                _ensure_real_directory(calib_path.parent, create=True)
                history = []
                if calib_path.exists():
                    try:
                        history = _read_json_file(calib_path, [])
                        if not isinstance(history, list):
                            history = [history]
                    except Exception:
                        history = []
                history.append(data)
                history = history[-5:]   # rolling window of last 5 runs
                _atomic_write_text(calib_path, json.dumps(history, indent=2))
                return self.send_text(200, json.dumps({'ok': True, 'history_size': len(history)}), 'application/json')
            except Exception as e:
                return self.send_text(400, json.dumps({'error': _bound_text(str(e), MAX_ERROR_BYTES)}), 'application/json')
        if path == '/api/admin/ca/refresh':
            return self.send_text(200, json.dumps(_refresh_ca_from_server()), 'application/json')
        if path == '/api/admin/device/reboot':
            try:
                payload = _parse_request_json(body) if body and body.strip() else {}
                _require_request_fields(payload, {'confirm'})
                result = _reboot_device(bool(payload.get('confirm')))
            except Exception as e:
                return self.send_text(400, json.dumps({'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES)}), 'application/json')
            return self.send_text(200 if result.get('ok') else 400, json.dumps(result), 'application/json')
        if path == '/api/admin/display-count':
            try:
                payload = _parse_request_json(body) if body and body.strip() else {}
                _require_request_fields(payload, {'max_displays'})
                value = payload.get('max_displays')
                result = _write_display_count(None if value in (None, '', 'auto') else int(value))
                return self.send_text(200, json.dumps(result), 'application/json')
            except Exception as e:
                return self.send_text(400, json.dumps({'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES)}), 'application/json')
        if path == '/api/admin/touch-binding':
            try:
                payload = _parse_request_json(body) if body and body.strip() else {}
                _require_request_fields(payload, {
                    'device_path', 'path', 'device_name', 'target_display_indexes',
                    'display_indexes', 'display_index', 'allow_joined_displays', 'requested_by',
                })
                result = _write_touch_binding(payload)
                return self.send_text(200, json.dumps(result), 'application/json')
            except Exception as e:
                return self.send_text(400, json.dumps({'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES)}), 'application/json')
        if path == '/api/admin/client-backup':
            result = _create_client_software_backup()
            return self.send_text(200 if result.get('ok') else 500, json.dumps(result), 'application/json')
        if path == '/api/admin/services/restart':
            r = _safe_run(['systemctl', '--user', 'restart', 'screentra-client-heartbeat.service', 'screentra-client-actor.service'], timeout=8)
            return self.send_text(200, json.dumps({'ok': r.get('ok'), 'restart': r}), 'application/json')
        # GET /api/client-config.json — current cached config (heartbeat's view of server state)
        if path == '/api/client-config.json':
            cfg_path = Handler.cache_dir / 'client-config.json'
            try:
                data = _read_json_file(cfg_path, {})
                return self.send_text(200, json.dumps(data), 'application/json')
            except Exception:
                return self.send_text(404, json.dumps({'error': 'no config yet'}), 'application/json')
        # POST /api/client-config.json — save theme (or other fields) to local config.
        # Heartbeat reads this on next cycle and sends it to the server.
        if method == 'POST' and path == '/api/client-config.json':
            try:
                payload = _parse_request_json(body) if body and body.strip() else {}
            except Exception:
                return self.send_text(400, json.dumps({'ok': False, 'error': 'invalid json'}), 'application/json')
            cfg_path = Handler.cache_dir / 'client-config.json'
            try:
                try:
                    data = _read_json_file(cfg_path, {})
                except Exception:
                    data = {}
                for k in ['theme']:
                    if k in payload:
                        data[k] = payload[k]
                _ensure_real_directory(cfg_path.parent, create=True)
                _atomic_write_text(cfg_path, json.dumps(data, indent=2))
                return self.send_text(200, json.dumps({'ok': True}), 'application/json')
            except Exception as e:
                return self.send_text(500, json.dumps({'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES)}), 'application/json')
        return self.send_text(404, json.dumps({'error': 'not found'}), 'application/json')
    def log_message(self, fmt, *args):
        pass
    def send_text(self, status, text, ctype='text/plain'):
        data = text.encode()
        self.send_response(status)
        self.send_header('Content-Type', ctype)
        self.send_header('Content-Length', str(len(data)))
        self.send_header('Cache-Control', 'no-store')
        self.end_headers()
        self.wfile.write(data)
    def _cached_player_html(self) -> str:
        display_index = int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0'))
        html = PLAYER_HTML.replace('<title>Screentra Cast Cached Player</title>', f'<title>Screentra Cast Display {display_index}</title>')
        html = html.replace('__SCREENTRA_SERVER_URL__', json.dumps(_live_player_url() or ''))
        html = html.replace('__SCREENTRA_CLIENT_ID__', json.dumps(_client_id_from_env() or _client_id_from_cache() or '').replace('<', '\\u003c'))
        synced = _synced_fonts(self.cache_dir)
        html = html.replace('</head>', '<style id="synced-fonts">' + _synced_font_css(self.cache_dir) + '</style><script>window.__SYNCED_FONT_FAMILIES=' + json.dumps(sorted({f['family'] for f in synced})).replace('<', '\\u003c') + ';</script></head>', 1)
        return html

    def do_GET(self):
        path = unquote(self.path.split('?',1)[0])
        if not LOCAL_ADMIN_ENABLED and (path == '/login' or path == '/login.html' or path == '/admin.html' or path.startswith('/api/admin')):
            return self.send_text(404, 'not found')
        if path == '/camera-stream.mjpeg':
            # Phase 6 (0.1.12): the local ffmpeg relay is gone; camera widgets are screentra.camera add-on widgets
            # and play in the live server player.
            return self.send_text(410, 'camera stream removed; cameras play in the live player (screentra.camera)')
        if path.startswith('/assets/synced-fonts/'):
            name = path[len('/assets/synced-fonts/'):]
            if not SYNCED_FONT_FILENAME_RE.match(name) or name not in {f['filename'] for f in _synced_fonts(self.cache_dir)}:
                return self.send_text(404, 'font not found')
            try:
                data = _read_real_file(Path(self.cache_dir) / 'fonts' / name, 8 * 1024 * 1024)
            except Exception:
                return self.send_text(404, 'font not found')
            self.send_response(200)
            self.send_header('Content-Type', 'font/woff2')
            self.send_header('Content-Length', str(len(data)))
            self.send_header('Cache-Control', 'no-cache')
            self.end_headers()
            self.wfile.write(data)
            return
        if path.startswith('/assets/weather/meteocons/'):
            try:
                proxied = _proxy_weather_icon_asset_cached(path, self.cache_dir)
                if proxied is None:
                    return self.send_text(404, 'weather icon not found')
                status, content_type, data = proxied
                self.send_response(status)
                self.send_header('Content-Type', content_type)
                self.send_header('Content-Length', str(len(data)))
                self.send_header('Cache-Control', 'public, max-age=86400')
                self.end_headers()
                self.wfile.write(data)
                return
            except Exception:
                return self.send_text(502, 'weather icon unavailable')
        if path in ('/api/weather/forecast', '/api/ics-proxy', '/api/traffic/events'):
            try:
                query = urllib.parse.urlparse(self.path).query
                proxied = _proxy_live_data_request_cached(path, query, self.cache_dir)
                if proxied is None:
                    return self.send_text(503, json.dumps({'error': 'live server unavailable'}), 'application/json')
                status, content_type, data = proxied
                self.send_response(status)
                self.send_header('Content-Type', content_type)
                self.send_header('Content-Length', str(len(data)))
                self.send_header('Cache-Control', 'no-store')
                self.end_headers()
                self.wfile.write(data)
                return
            except Exception:
                return self.send_text(502, json.dumps({'error': 'live data proxy failed'}), 'application/json')
        if path in ('/login', '/login.html'):
            return self.send_text(200, _admin_login_html(), 'text/html; charset=utf-8')
        if path == '/api/admin/auth/status':
            return self.send_text(200, json.dumps(_admin_auth_payload(self)), 'application/json')
        if _admin_requires_auth(path) and not _session_user(self.headers.get('Cookie', '')):
            if path.startswith('/api/'):
                return self.send_text(401, json.dumps({'error': 'auth required', **_auth_source()}), 'application/json')
            return self.send_text(200, _admin_login_html(), 'text/html; charset=utf-8')
        if os.environ.get('RIPLEY_ADMIN_MODE', '').lower() in ('1', 'true', 'yes') and path in ('/', '/admin.html'):
            return self.send_text(200, ADMIN_HTML, 'text/html; charset=utf-8')
        # GET /api/client-config.json — current cached heartbeat config (layout + theme)
        if path == '/api/client-config.json':
            cfg_path = Handler.cache_dir / 'client-config.json'
            try:
                data = _read_json_file(cfg_path, {})
                return self.send_text(200, json.dumps(data), 'application/json')
            except Exception:
                return self.send_text(404, json.dumps({'error': 'no config yet'}), 'application/json')
        if path == '/offline-handoff':
            return self.send_text(200, OFFLINE_HANDOFF_HTML, 'text/html; charset=utf-8')
        if path == '/api/offline/status':
            return self.send_text(200, json.dumps(_offline_spool().stats()), 'application/json')
        if path == '/assets/runtime/player-embed.js':
            embed = _player_runtime_embed_js(self.cache_dir)
            if embed is None:
                return self.send_text(404, '/* no cached player runtime */', 'application/javascript; charset=utf-8')
            return self.send_text(200, embed, 'application/javascript; charset=utf-8')
        if path == '/cached':
            return self.send_text(200, self._cached_player_html(), 'text/html; charset=utf-8')
        if path in ('/', '/player.html'):
            display_index = int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0'))
            layout_target = Handler.cache_dir / f'assigned-layout-display-{display_index}.json'
            # Legacy fallback belongs to display 0 only. Other displays must not render
            # display 0's cached assignment when their own display cache is absent.
            if display_index == 0 and not layout_target.exists():
                layout_target = Handler.cache_dir / 'assigned-layout.json'

            # No assigned layout on disk for THIS display -> show the rich
            # no-layout page (touch detection, gear modal, build info, exit
            # button) instead of redirecting to the server's minimal fallback
            # card. This gives the operator everything they need to configure
            # the touchscreen + pick a layout right from the screen.
            if not layout_target.exists() and SHOW_NO_LAYOUT_SCREEN:
                try:
                    no_layout_path = Path(__file__).with_name('no-layout.html')
                    html = _read_real_file(no_layout_path, MAX_STATIC_HTML_BYTES).decode('utf-8')
                    html = html.replace('<title>Screentra Cast Player display</title>', f'<title>Screentra Cast Player display {display_index}</title>')
                    return self.send_text(200, html, 'text/html; charset=utf-8')
                except Exception:
                    pass

            # When a layout is assigned AND the configured server is reachable,
            # redirect the kiosk to live /player.html so weather/calendar/clock/
            # image widgets render with full data via the server-side iframes.
            # Server's player.html looks up the display by *connector*
            # (DP-2/DP-4/...) rather than by index, so we read the connector
            # from the heartbeat's cached client-config.json when available;
            # fall back to the index.
            live_url = _live_player_url()
            if (ENABLE_LIVE_PLAYER_REDIRECT
                    and _heartbeat_has_live_assignment(self.cache_dir)
                    and live_url
                    and _server_reachable(live_url, LIVE_PROBE_TIMEOUT_SECS)):
                connector = _connector_for_display_index(display_index)
                if connector:
                    client_id = _client_id_from_env() or _client_id_from_cache()
                    capability = _fetch_player_capability(live_url, client_id, display_index, self.cache_dir) if client_id else None
                    if capability:
                        renderer_url = f'http://127.0.0.1:{self.server.server_port}/'
                        if _server_supports_boot_post(live_url):
                            return self.send_text(200, _live_player_boot_post_html(live_url, connector, client_id, capability, renderer_url), 'text/html; charset=utf-8')
                        return self.send_text(200, _live_player_redirect_html(live_url, display_index, connector, client_id, capability, renderer_url), 'text/html; charset=utf-8')

            # No live server reachable (offline mode). Render the offline
            # cached layout from the renderer script's PLAYER_HTML constant.
            return self.send_text(200, self._cached_player_html(), 'text/html; charset=utf-8')
        if path == '/admin.html':
            return self.send_text(200, ADMIN_HTML, 'text/html; charset=utf-8')
        if path == '/api/admin/status':
            return self.send_text(200, json.dumps(_admin_status()), 'application/json')
        if path == '/api/admin/certificates':
            return self.send_text(200, json.dumps(_cert_info()), 'application/json')
        if path == '/api/admin/client-backup/download':
            query = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
            fname = (query.get('file') or [''])[0]
            safe_name = Path(fname).name
            root = _client_backup_root()
            candidate = root / safe_name
            metadata = os.lstat(candidate) if candidate.exists() or candidate.is_symlink() else None
            if metadata is None or stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
                return self.send_text(404, 'backup not found')
            target = candidate.resolve()
            try:
                target.relative_to(root.resolve())
            except Exception:
                return self.send_text(403, 'forbidden')
            try:
                data = _read_real_file(candidate, maximum=MAX_BACKUP_DOWNLOAD_BYTES)
            except ValueError as error:
                if 'exceeds' in str(error) or 'bounded' in str(error):
                    return self.send_text(413, 'backup too large')
                return self.send_text(403, 'forbidden')
            self.send_response(200)
            self.send_header('Content-Type', 'application/gzip')
            self.send_header('Content-Length', str(len(data)))
            self.send_header('Content-Disposition', 'attachment; filename="' + safe_name.replace('"', '') + '"')
            self.send_header('Cache-Control', 'no-store')
            self.end_headers(); self.wfile.write(data); return
        if path == '/api/admin/logs':
            query = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
            target = (query.get('target') or ['heartbeat'])[0]
            return self.send_text(200, json.dumps(_admin_logs(target)), 'application/json')
        if path == '/no-layout.html':
            display_index = int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0'))
            no_layout_path = Path(__file__).with_name('no-layout.html')
            html = _read_real_file(no_layout_path, MAX_STATIC_HTML_BYTES).decode('utf-8')
            html = html.replace('<title>Screentra Cast Player display</title>', f'<title>Screentra Cast Player display {display_index}</title>')
            return self.send_text(200, html, 'text/html; charset=utf-8')
        if path == '/touch-calibration.html':
            # Serve the touchscreen calibration test page. Lives next to
            # the renderer script and reads RIPLEY_DISPLAY_INDEX for the
            # results so per-display calibration is recorded separately.
            try:
                calibration_path = Path(__file__).with_name('touch-calibration.html')
                html = _read_real_file(calibration_path, MAX_STATIC_HTML_BYTES).decode('utf-8')
                return self.send_text(200, html, 'text/html; charset=utf-8')
            except FileNotFoundError:
                return self.send_text(404, 'calibration page not installed', 'text/plain')
        if path == '/api/live-available':
            # Offline-first (0.1.13): the cached page polls this and goes back to the live player once the
            # server answers again, so the display catches up on its own after an outage.
            live_url = _live_player_url()
            available = bool(ENABLE_LIVE_PLAYER_REDIRECT and live_url
                             and _heartbeat_has_live_assignment(self.cache_dir)
                             and _server_reachable(live_url, LIVE_PROBE_TIMEOUT_SECS))
            return self.send_text(200, json.dumps({'available': available}), 'application/json')
        if path == '/api/status.json':
            # Debug: track JS heartbeat from the kiosk page (UA has
            # 'Chrome' in it). External curls (this script's debugging)
            # don't reset the timer. If the page goes black but chromium
            # is still alive, JS may have stopped running (renderer
            # process stalled). A gap >15s since the last chrome hit is
            # a strong signal of that.
            import sys as _sys, time as _time
            _ua = self.headers.get('User-Agent', '')
            _is_chrome = 'Chrome' in _ua or 'Chromium' in _ua
            _now = _time.time()
            if _is_chrome:
                _last = getattr(Handler, '_last_chrome_status_hit', 0.0)
                _gap = _now - _last if _last else 0.0
                if _last and _gap > 15:
                    print(f'[{_time.strftime("%H:%M:%S")}] /api/status.json GAP={_gap:.1f}s from chrome  (JS may be stalled on page; check chromium renderer process)', file=_sys.stderr, flush=True)
                Handler._last_chrome_status_hit = _now
            else:
                # external probe — log but don't reset chrome timer
                print(f'[{_time.strftime("%H:%M:%S")}] /api/status.json external probe (UA={_ua[:40]!r})', file=_sys.stderr, flush=True)
            try:
                payload = _nl_status()
            except Exception as _e:
                import traceback as _tb; _tb.print_exc()
                payload = {'error': str(_e)}
            return self.send_text(200, json.dumps(payload), 'application/json')
        if path == '/api/touchscreen.json':
            try:
                devs = _nl_detect_touch_devices()
            except Exception as _e:
                import traceback as _tb; _tb.print_exc()
                devs = []
            sel = None
            _tp = Handler.cache_dir / 'touch-device.json'
            if _tp.exists():
                try:
                    sel = _read_json_file(_tp, {}).get('path')
                except Exception:
                    pass
            return self.send_text(200, json.dumps({'devices': devs, 'selected': sel}), 'application/json')
        if path == '/api/cursor-config.json':
            # Read hide_secs from RIPLEY_CURSOR_HIDE_SECS env (default 3.5).
            # The player installer sets this from the operator's kiosk-config,
            # which writes ~/.local/share/screentra-client/config.json.
            hide_secs = float(os.environ.get('RIPLEY_CURSOR_HIDE_SECS', '3.5'))
            return self.send_text(200, json.dumps({'hide_secs': hide_secs}), 'application/json')
        if path == '/api/touch-calibration.json':
            # GET: return last 5 calibration results (or 404 if none).
            calib_path = Handler.cache_dir / 'touch-calibration.json'
            if not calib_path.exists():
                return self.send_text(404, json.dumps({'error': 'no calibration yet'}), 'application/json')
            return self.send_text(200, json.dumps(_read_json_file(calib_path, [])), 'application/json')
        if path == '/health':
            return self.send_text(200, 'ok')
        if path == '/assigned-layout.json':
            display_index = int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0'))
            target = self.cache_dir / f'assigned-layout-display-{display_index}.json'
            if display_index == 0 and not target.exists():
                target = self.cache_dir / 'assigned-layout.json'
            if not target.exists():
                return self.send_text(404, '{}', 'application/json')
            layout = _layout_with_capture_pin(_read_json_file(target, {}), self.cache_dir, display_index)
            return self.send_text(200, json.dumps(_camera_public_layout(layout)), 'application/json')
        if path == '/client-config.json':
            target = self.cache_dir / path.lstrip('/')
            if not target.exists():
                return self.send_text(404, '{}', 'application/json')
            return self.send_text(200, json.dumps(_read_json_file(target, {})), 'application/json')
        # Optional cached asset serving under cache/assets
        safe = Path(path.lstrip('/'))
        candidate = self.cache_dir / safe
        try:
            candidate_metadata = os.lstat(candidate)
        except FileNotFoundError:
            return self.send_text(404, 'not found')
        if stat.S_ISLNK(candidate_metadata.st_mode) or not stat.S_ISREG(candidate_metadata.st_mode):
            return self.send_text(403, 'forbidden')
        target = candidate.resolve()
        try:
            target.relative_to(self.cache_dir.resolve())
        except Exception:
            return self.send_text(403, 'forbidden')
        try:
            data = _read_real_file(candidate, maximum=MAX_CACHED_ASSET_BYTES)
        except ValueError as error:
            if 'exceeds' in str(error) or 'bounded' in str(error):
                return self.send_text(413, 'asset too large')
            return self.send_text(403, 'forbidden')
        self.send_response(200)
        self.send_header('Content-Type', mimetypes.guess_type(str(target))[0] or 'application/octet-stream')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers(); self.wfile.write(data); return
        return self.send_text(404, 'not found')

def main():
    ap=argparse.ArgumentParser()
    ap.add_argument('--host', default=os.environ.get('RIPLEY_RENDER_HOST','127.0.0.1'))
    ap.add_argument('--port', type=int, default=None)
    ap.add_argument('--cache-dir', default=os.environ.get('RIPLEY_CLIENT_CACHE_DIR', str(Path.home()/'.local/share/screentra-client/cache')))
    args=ap.parse_args()
    if args.port is None:
        args.port = int(os.environ.get('RIPLEY_RENDER_PORT', str(int(os.environ.get('RIPLEY_RENDER_BASE_PORT','3900')) + int(os.environ.get('RIPLEY_DISPLAY_INDEX','0')))))
    Handler.cache_dir=Path(args.cache_dir)
    _ensure_real_directory(Handler.cache_dir, create=True)
    print(f'Screentra Cast cached player renderer listening on http://{args.host}:{args.port}/ using {Handler.cache_dir}', flush=True)
    threading.Thread(target=_live_data_warm_loop, args=(Handler.cache_dir,), daemon=True, name='live-data-warm').start()
    threading.Thread(target=_offline_flush_loop, args=(Handler.cache_dir,), daemon=True, name='offline-spool-flush').start()
    threading.Thread(target=_player_runtime_loop, args=(Handler.cache_dir,), daemon=True, name='player-runtime').start()
    ThreadingHTTPServer((args.host,args.port), Handler).serve_forever()
if __name__=='__main__': main()

PY_RENDERER
chmod +x "$RENDERER"

cat > "$GPU_HEALTH" <<'PY_GPU_HEALTH'
#!/usr/bin/env python3
from __future__ import annotations
import json
import os
import re
import selectors
import shutil
import subprocess
import sys
import time
from pathlib import Path


MAX_FILE_READ_BYTES = 4096
MAX_SUBPROCESS_OUTPUT_BYTES = 64 * 1024
MAX_GPU_RECORDS = 16
MAX_GPU_NAME_BYTES = 256


def _read(path: Path) -> str | None:
    try:
        with path.open('rb') as handle:
            raw = handle.read(MAX_FILE_READ_BYTES)
        return raw.decode(errors='replace').strip()
    except Exception:
        return None


def _num(text: str | None) -> float | None:
    if text is None:
        return None
    try:
        return float(str(text).strip().replace('%', '').replace('MiB', '').replace('MHz', ''))
    except Exception:
        return None


def _temp_value(raw: str | None) -> float | None:
    v = _num(raw)
    if v is None:
        return None
    c = v / 1000.0 if abs(v) > 1000 else v
    if -30.0 < c < 140.0:
        return round(c, 1)
    return None


def _mhz_value(raw: str | None) -> float | None:
    v = _num(raw)
    if v is None or v <= 0:
        return None
    mhz = v / 1000000.0 if v > 1000000 else v / 1000.0 if v > 1000 else v
    return round(mhz, 0) if mhz > 0 else None




def _bound_subprocess_output(value: str) -> str:
    encoded = str(value).encode('utf-8', errors='replace')
    return encoded[:MAX_SUBPROCESS_OUTPUT_BYTES].decode('utf-8', errors='ignore')


def _bound_gpu_name(value: str) -> str:
    encoded = str(value).encode('utf-8', errors='replace')
    return encoded[:MAX_GPU_NAME_BYTES].decode('utf-8', errors='ignore').strip()


def _run(args: list[str], timeout: float = 2.0) -> tuple[int, str, str]:
    process = None
    try:
        process = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        selector = selectors.DefaultSelector()
        stdout = bytearray()
        stderr = bytearray()
        for stream, buffer in ((process.stdout, stdout), (process.stderr, stderr)):
            selector.register(stream, selectors.EVENT_READ, buffer)
        deadline = time.monotonic() + timeout
        try:
            while selector.get_map():
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError('subprocess timed out')
                for key, _ in selector.select(remaining):
                    chunk = os.read(key.fileobj.fileno(), 8192)
                    if not chunk:
                        selector.unregister(key.fileobj)
                        key.fileobj.close()
                        continue
                    buffer = key.data
                    if len(buffer) + len(chunk) > MAX_SUBPROCESS_OUTPUT_BYTES:
                        raise ValueError('subprocess output exceeded its limit')
                    buffer.extend(chunk)
        finally:
            selector.close()
        returncode = process.wait(timeout=max(0.1, deadline - time.monotonic()))
        return returncode, _bound_subprocess_output(stdout.decode('utf-8', errors='replace')).strip(), _bound_subprocess_output(stderr.decode('utf-8', errors='replace')).strip()
    except Exception as e:
        if process is not None and process.poll() is None:
            process.kill()
            process.wait(timeout=1)
        return 127, '', _bound_subprocess_output(str(e))
    finally:
        if process is not None:
            for stream in (process.stdout, process.stderr):
                if stream is not None:
                    stream.close()


def pci_gpus() -> list[dict]:
    gpus = []
    lspci = shutil.which('lspci')
    if lspci:
        rc, out, err = _run([lspci, '-nn'], timeout=2.0)
        if rc == 0:
            for line in out.splitlines():
                low = line.lower()
                if 'vga compatible controller' in low or '3d controller' in low or 'display controller' in low:
                    vendor = 'unknown'
                    if 'nvidia' in low:
                        vendor = 'nvidia'
                    elif 'intel' in low:
                        vendor = 'intel'
                    elif 'amd' in low or 'ati' in low or 'advanced micro devices' in low:
                        vendor = 'amd'
                    gpus.append({'vendor': vendor, 'name': _bound_gpu_name(line), 'source': 'lspci'})
                    if len(gpus) >= MAX_GPU_RECORDS:
                        break
            if gpus:
                return gpus
    # Sysfs fallback without pciutils.
    for dev in sorted(Path('/sys/class/drm').glob('card*/device')):
        vendor_id = _read(dev / 'vendor') or ''
        device_id = _read(dev / 'device') or ''
        vendor = {'0x10de': 'nvidia', '0x8086': 'intel', '0x1002': 'amd', '0x1022': 'amd'}.get(vendor_id.lower(), 'unknown')
        if vendor != 'unknown' or device_id:
            gpus.append({'vendor': vendor, 'name': _bound_gpu_name(f'{vendor} GPU {vendor_id} {device_id}'.strip()), 'source': str(dev)})
            if len(gpus) >= MAX_GPU_RECORDS:
                break
    return gpus


def drm_usage() -> dict | None:
    for busy in sorted(Path('/sys/class/drm').glob('card*/device/gpu_busy_percent')):
        v = _num(_read(busy))
        if v is None:
            continue
        out = {'percent': v, 'device': busy.parent.parent.name, 'source': str(busy), 'method': 'drm-gpu_busy_percent'}
        try:
            total = int((_read(busy.parent / 'mem_info_vram_total') or '0').strip())
            used = int((_read(busy.parent / 'mem_info_vram_used') or '0').strip())
            if total > 0:
                out.update({'vram_total_bytes': total, 'vram_used_bytes': used, 'vram_percent': round((used / total) * 100.0, 1)})
        except Exception:
            pass
        return out
    return None


def hwmon_for(names: tuple[str, ...]) -> dict | None:
    for hw in sorted(Path('/sys/class/hwmon').glob('hwmon*')):
        name = (_read(hw / 'name') or '').lower()
        if not any(n in name for n in names):
            continue
        out = {'device': name or hw.name, 'source': str(hw), 'method': 'hwmon'}
        for temp in sorted(hw.glob('temp*_input')):
            c = _temp_value(_read(temp))
            if c is not None:
                out['temp_c'] = c
                break
        for freq in sorted(hw.glob('freq*_input')):
            mhz = _mhz_value(_read(freq))
            if mhz is not None:
                out['frequency_mhz'] = mhz
                break
        # Some Intel/AMD drivers use gt_*/pp_* files under DRM device.
        return out
    return None


def intel_extra(out: dict) -> dict:
    # i915/xe can expose RPS/GT clocks under DRM debug/sysfs depending on kernel.
    for dev in sorted(Path('/sys/class/drm').glob('card*/device')):
        driver = ''
        try:
            driver = dev.resolve().joinpath('driver').resolve().name.lower()
        except Exception:
            pass
        if driver not in ('i915', 'xe'):
            continue
        out.setdefault('device', driver)
        out.setdefault('source', str(dev))
        out.setdefault('method', 'intel-sysfs')
        for name in ('gt_cur_freq_mhz', 'gt_act_freq_mhz', 'rps_cur_freq_mhz'):
            mhz = _num(_read(dev / name))
            if mhz and mhz > 0:
                out['frequency_mhz'] = round(mhz, 0)
                break
        break
    return out


def nvidia_smi() -> dict | None:
    smi = shutil.which('nvidia-smi')
    if not smi:
        return None
    query = 'name,utilization.gpu,temperature.gpu,memory.used,memory.total,driver_version'
    rc, out, err = _run([smi, f'--query-gpu={query}', '--format=csv,noheader,nounits'], timeout=3.0)
    if rc != 0 or not out:
        return {'vendor': 'nvidia', 'method': 'nvidia-smi', 'source': smi, 'available': False, 'error': err or out or f'exit {rc}'}
    line = out.splitlines()[0]
    parts = [p.strip() for p in line.split(',')]
    while len(parts) < 6:
        parts.append('')
    name, util, temp, used, total, driver = parts[:6]
    used_f, total_f = _num(used), _num(total)
    result = {
        'vendor': 'nvidia', 'device': name or 'NVIDIA GPU', 'percent': _num(util), 'temp_c': _num(temp),
        'memory_used_mib': used_f, 'memory_total_mib': total_f, 'driver_version': driver or None,
        'source': smi, 'method': 'nvidia-smi', 'available': True,
    }
    if used_f is not None and total_f and total_f > 0:
        result['vram_percent'] = round((used_f / total_f) * 100.0, 1)
    return result


def classify_health(g: dict) -> dict:
    pct = g.get('percent')
    temp = g.get('temp_c')
    vram = g.get('vram_percent')
    level = 'unknown'
    notes: list[str] = []
    if pct is None:
        notes.append('usage telemetry unavailable')
    elif pct < 60:
        level = 'ok'
    elif pct < 85:
        level = 'busy'
        notes.append('GPU is working but has headroom pressure')
    else:
        level = 'hot'
        notes.append('GPU utilization is high for a signage player')
    if temp is not None:
        if temp >= 90:
            level = 'hot'; notes.append('GPU temperature is very high')
        elif temp >= 80 and level == 'ok':
            level = 'busy'; notes.append('GPU temperature is warm')
    if vram is not None and vram >= 85:
        level = 'busy' if level == 'ok' else level
        notes.append('GPU memory usage is high')
    if level == 'unknown' and (temp is not None or g.get('frequency_mhz') is not None):
        level = 'telemetry-partial'
    g['health'] = level
    g['health_notes'] = notes
    return g


def main() -> int:
    gpus = pci_gpus()
    vendors = {g.get('vendor') for g in gpus}
    out: dict = {'available': False, 'vendor': None, 'device': None, 'source': None, 'gpus': gpus, 'packages': {}}

    # NVIDIA proprietary path first: this is the only reliable NVIDIA utilization source.
    if 'nvidia' in vendors or shutil.which('nvidia-smi'):
        nv = nvidia_smi()
        if nv:
            out.update(nv)
            out['available'] = bool(nv.get('available', True))
            if not out['available']:
                out['packages']['debian'] = ['nvidia-smi or nvidia-utils package from Debian non-free-firmware/non-free repository']
            print(json.dumps(classify_health(out)))
            return 0

    drm = drm_usage()
    if drm:
        out.update(drm)
        # Guess vendor from card's PCI id if available.
        out['vendor'] = next((g.get('vendor') for g in gpus if g.get('vendor') != 'unknown'), out.get('vendor'))
        out['available'] = True
        print(json.dumps(classify_health(out)))
        return 0

    if 'amd' in vendors:
        h = hwmon_for(('amdgpu', 'radeon')) or {}
        out.update(h)
        out.update({'vendor': 'amd', 'available': bool(h), 'packages': {'debian': ['mesa-utils', 'libgl1-mesa-dri', 'firmware-amd-graphics']}})
        print(json.dumps(classify_health(out)))
        return 0

    if 'intel' in vendors:
        h = hwmon_for(('i915', 'xe', 'intel')) or {}
        h = intel_extra(h)
        out.update(h)
        out.update({'vendor': 'intel', 'available': bool(h.get('temp_c') is not None or h.get('frequency_mhz') is not None or h.get('source')), 'packages': {'debian': ['intel-gpu-tools', 'mesa-utils', 'libgl1-mesa-dri', 'firmware-misc-nonfree']}})
        if shutil.which('intel_gpu_top'):
            out['tool_available'] = 'intel_gpu_top'
            out['note'] = 'intel_gpu_top installed; live utilization may require elevated/capability access, so admin card uses safe sysfs telemetry.'
        print(json.dumps(classify_health(out)))
        return 0

    # Last chance: hwmon names can reveal vendor even without lspci.
    for vendor, names in [('amd', ('amdgpu', 'radeon')), ('intel', ('i915', 'xe', 'intel')), ('nvidia', ('nvidia',))]:
        h = hwmon_for(names)
        if h:
            out.update(h); out.update({'vendor': vendor, 'available': True})
            print(json.dumps(classify_health(out)))
            return 0

    out['error'] = 'No supported GPU telemetry source found. Install pciutils for GPU identification; NVIDIA needs nvidia-smi; Intel may need intel-gpu-tools/Mesa firmware.'
    out['packages']['debian'] = ['pciutils', 'mesa-utils', 'libgl1-mesa-dri', 'intel-gpu-tools', 'firmware-amd-graphics', 'firmware-misc-nonfree']
    print(json.dumps(classify_health(out)))
    return 0


if __name__ == '__main__':
    raise SystemExit(main())

PY_GPU_HEALTH
chmod +x "$GPU_HEALTH"

cat > "$INSTALL_DIR/screentra-display-detect.py" <<'PY_DETECT_FILE'
#!/usr/bin/env python3
"""Detect displays on a Linux box by reading /sys/class/drm.

Each connector is a display_index in stable sort order. Returns a list of dicts
ready to send as the 'displays' field in heartbeat payload.
"""
from __future__ import annotations

import os
import re
from pathlib import Path
from typing import List, Dict, Any, Optional


MAX_SYSFS_VALUE_BYTES = 4096
MAX_DISPLAYS = 8


def _read(path: Path) -> str:
    try:
        with path.open('rb') as handle:
            return handle.read(MAX_SYSFS_VALUE_BYTES).decode('utf-8', errors='replace').strip()
    except Exception:
        return ""


def _read_int(path: Path) -> Optional[int]:
    try:
        return int(_read(path))
    except Exception:
        return None


def _read_float(path: Path) -> Optional[float]:
    try:
        return float(_read(path))
    except Exception:
        return None


def _connector_sort_key(connector: Dict[str, Any]) -> tuple[int, str]:
    """Keep physical connected outputs ahead of disconnected connectors."""
    status = connector.get('status')
    enabled = bool(connector.get('enabled'))
    if status == 'connected' and enabled:
        priority = 0
    elif status == 'connected':
        priority = 1
    else:
        priority = 2
    return priority, str(connector.get('name') or '')


def _gpu_metadata(entry: Path) -> Dict[str, Optional[str]]:
    """Return stable, non-secret GPU identity for a DRM connector."""
    card = entry.name.split('-', 1)[0]
    drm_device = card
    try:
        for candidate in sorted(Path('/dev/dri/by-path').glob(f'pci-*-{card}')):
            if candidate.name.endswith('-card') and candidate.exists():
                drm_device = str(candidate)
                break
    except Exception:
        pass
    device = entry / 'device'
    driver = ''
    try:
        driver = os.path.basename(os.path.realpath(device / 'driver'))
    except Exception:
        pass
    vendor = _read(device / 'vendor') or None
    device_id = _read(device / 'device') or None
    pci_match = re.search(r'pci-[^-]+-[^-]+-[^-]+', drm_device)
    gpu_id = pci_match.group(0) if pci_match else drm_device
    gpu_name = {
        '0x1002': 'AMD', '0x10de': 'NVIDIA', '0x8086': 'Intel',
    }.get((vendor or '').lower(), vendor or 'Unknown GPU')
    return {
        'gpu': gpu_name,
        'gpu_driver': driver or None,
        'gpu_vendor': vendor,
        'gpu_device': device_id,
        'drm_device': drm_device,
        'gpu_id': gpu_id,
    }


def display_key(display: Dict[str, Any]) -> str:
    """Stable blacklist key: DRM device identity plus connector."""
    return str(display.get('display_key') or f"{display.get('drm_device') or display.get('connector') or ''}|{display.get('connector') or ''}")


def detect_displays(max_displays: int = 8, blacklisted_keys=None) -> List[Dict[str, Any]]:
    """Return a list of detected DRM connector displays.

    Each entry: { display_index, connector, label, width, height, refresh_rate, enabled, connected }
    Returns an empty list when no physical DRM connector is present. Virtual
    displays are not supported.
    """
    drm_root = Path('/sys/class/drm')
    displays: List[Dict[str, Any]] = []
    try:
        display_limit = max(0, min(int(max_displays), MAX_DISPLAYS))
    except (TypeError, ValueError):
        display_limit = MAX_DISPLAYS

    blacklist = {str(value) for value in (blacklisted_keys or []) if isinstance(value, str) and value}
    if drm_root.exists():
        connectors = []
        for entry in sorted(drm_root.iterdir()):
            name = entry.name
            # cardN-CONNECTOR-N
            if not name.startswith('card') or '-' not in name:
                continue
            status = _read(entry / 'status')
            enabled = _read(entry / 'enabled') == 'enabled'
            # Retain disconnected connectors for stable bounded indexing; the
            # sort below keeps physical connected outputs first.
            connectors.append({'name': name, 'entry': entry, 'status': status, 'enabled': enabled})

        # Prefer connected outputs, with enabled outputs first.
        connectors.sort(key=_connector_sort_key)

        for idx, conn in enumerate(connectors):
            if idx >= display_limit:
                break
            entry = conn['entry']
            connector = conn['name'].split('-', 1)[1] if '-' in conn['name'] else conn['name']
            gpu = _gpu_metadata(entry)
            key = f"{gpu['drm_device']}|{connector}"
            if key in blacklist:
                continue
            width = _read_int(entry / 'modes') and None
            # best-effort parse modes file (similar to display.rs parse_mode_line)
            width_val = None
            height_val = None
            try:
                first_mode = _read(entry / 'modes').splitlines()[0] if (entry / 'modes').exists() else ''
                if 'x' in first_mode:
                    parts = first_mode.split('x')
                    width_val = int(parts[0])
                    height_val = int(parts[1])
            except Exception:
                pass
            label = f"{connector} ({conn['status']})"
            displays.append({
                'display_index': idx,
                'connector': connector,
                'label': label,
                'width': width_val,
                'height': height_val,
                'refresh_rate': 60.0 if conn['enabled'] else None,
                'connected': conn['status'] == 'connected',
                'enabled': conn['enabled'] and conn['status'] == 'connected',
                'last_error': None,
                **gpu,
                'display_key': key,
            })

    # No physical connector means no supported display. Never synthesize a
    # virtual output: the player is a physical-display-only appliance.
    return displays

PY_DETECT_FILE

cat > "$DISPLAY_GOVERNANCE" <<'PY_DISPLAY_GOVERNANCE'
#!/usr/bin/env python3
"""Screentra Cast player display governance.

Counts connected DRM connectors and writes `config.json` next to the player
runtime state.

Idempotent: safe to re-run after a hotplug or display reconfiguration.
"""
from __future__ import annotations

import argparse
import json
import os
import stat
import sys
import tempfile
from pathlib import Path
from typing import Any, Dict, List

# Local import without circular dep risk. The detect module ships as a
# hyphenated filename (`screentra-display-detect.py`) so it isn't a normal
# importable name; load it via importlib.
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import importlib.util as _ilu
_det_path = os.path.join(os.path.dirname(os.path.abspath(__file__)),
                         "screentra-display-detect.py")
_spec = _ilu.spec_from_file_location("screentra_display_detect", _det_path)
if _spec is None or _spec.loader is None:
    raise RuntimeError(f"cannot load detect module from {_det_path}")
_det = _ilu.module_from_spec(_spec)
sys.modules["screentra_display_detect"] = _det
_spec.loader.exec_module(_det)


CONFIG_DEFAULTS: Dict[str, Any] = {
    # Number of connected+enabled DRM connectors the installer found. The
    # renderer / kiosk-launcher uses this as the upper bound. Re-detected on
    # every run; never mutated by the actor.
    "installer_detected_max_displays": 0,
    # Optional operator-set cap (per-box). None means every connected physical
    # display is eligible, including displays with no touch/input device.
    "max_displays": None,
    "display_blacklist": [],
    # Cache of the most recent detection for offline debugging. Useful when
    # the user opens /admin and the display count looks wrong after a
    # hotplug or cable swap.
    "last_detected_displays": [],
}


def detect_count(max_scan: int = 16) -> int:
    """Return the count of connected physical DRM connectors, capped at max_scan.

    Count connected connectors even if currently disabled in the compositor, so
    an operator can re-enable DP-4 after touchscreen-only mode turned it off.
    """
    config = load_config(Path(os.environ.get('SCREENTRA_CLIENT_DIR') or os.environ.get('RIPLEY_CLIENT_DIR') or os.path.expanduser('~/.local/share/screentra-client')) / 'config.json')
    displays = _det.detect_displays(max_displays=max_scan, blacklisted_keys=config.get('display_blacklist'))
    return sum(1 for d in displays if d.get("connected", d.get("enabled")))


def detect_full(max_scan: int = 16) -> List[Dict[str, Any]]:
    """Return the raw detection list (same shape as heartbeat 'displays' field)."""
    config_path = Path(os.environ.get('SCREENTRA_CLIENT_DIR') or os.environ.get('RIPLEY_CLIENT_DIR') or os.path.expanduser('~/.local/share/screentra-client')) / 'config.json'
    config = load_config(config_path)
    return _det.detect_displays(max_displays=max_scan, blacklisted_keys=config.get('display_blacklist'))


def _ensure_real_directory(path: Path, create: bool = False) -> bool:
    absolute = Path(os.path.abspath(os.fspath(path)))
    current = Path(absolute.anchor)
    for part in absolute.parts[1:]:
        current /= part
        try:
            metadata = os.lstat(current)
        except FileNotFoundError:
            if not create:
                return False
            current.mkdir()
            metadata = os.lstat(current)
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
            raise ValueError('display governance directory is not a real directory')
    return True


def _read_real_file(path: Path, maximum: int = 1 << 20) -> bytes:
    absolute = Path(os.path.abspath(os.fspath(path)))
    current = Path(absolute.anchor)
    for part in absolute.parts[1:]:
        current /= part
        metadata = os.lstat(current)
        if stat.S_ISLNK(metadata.st_mode):
            raise ValueError('display governance path contains a symlink')
    descriptor = os.open(absolute, os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0))
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > maximum:
            raise ValueError('display governance file is not bounded')
        raw = os.read(descriptor, maximum + 1)
    finally:
        os.close(descriptor)
    if len(raw) > maximum:
        raise ValueError('display governance file exceeds its bound')
    return raw


def _reject_duplicate_json_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('duplicate JSON object key')
        result[key] = value
    return result


def load_config(config_path: Path) -> Dict[str, Any]:
    """Load config.json (or return defaults) without writing."""
    if not config_path.exists():
        return dict(CONFIG_DEFAULTS)
    try:
        cfg = json.loads(
            _read_real_file(config_path).decode('utf-8'),
            object_pairs_hook=_reject_duplicate_json_keys,
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError('non-standard JSON constant')),
        )
    except Exception:
        # Corrupt config.json → return defaults but don't clobber; caller decides.
        return dict(CONFIG_DEFAULTS)
    out = dict(CONFIG_DEFAULTS)
    if isinstance(cfg, dict):
        out.update(cfg)
    return out


def write_config(config_path: Path, *, installer_detected_max_displays: int,
                 max_displays, last_detected_displays: List[Dict[str, Any]]) -> None:
    """Atomically write config.json. max_displays=None means "no override".

    Preserve operator-managed keys such as touch_binding; display-governance owns
    only the display-count/detection fields.
    """
    cfg = load_config(config_path)
    cfg.update({
        "installer_detected_max_displays": int(installer_detected_max_displays),
        "max_displays": max_displays,
        "last_detected_displays": last_detected_displays,
    })
    _ensure_real_directory(config_path.parent, create=True)
    with tempfile.NamedTemporaryFile(
        mode="w",
        dir=config_path.parent,
        prefix=f".{config_path.name}.",
        suffix=".tmp",
        delete=False,
    ) as stream:
        json.dump(cfg, stream, indent=2)
        tmp = Path(stream.name)
    os.chmod(tmp, 0o600)
    os.replace(tmp, config_path)


def compute_active_max(config: Dict[str, Any]) -> int:
    """The value the renderer / kiosk-launcher should actually use."""
    installer = max(int(config.get("installer_detected_max_displays") or 0), 0)
    override = config.get("max_displays")
    if override is None:
        return installer
    try:
        override_i = max(int(override), 0)
    except (TypeError, ValueError):
        return installer
    # Operator cap cannot exceed what the hardware actually has.
    return min(installer, override_i)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--config-dir", default=os.environ.get(
        os.environ.get("SCREENTRA_CLIENT_DIR") or os.environ.get("RIPLEY_CLIENT_DIR") or os.path.expanduser("~/.local/share/screentra-client")))
    ap.add_argument("--max-scan", type=int, default=16)
    ap.add_argument("--print-only", action="store_true",
                    help="Detect and print to stdout; do not write config.json")
    args = ap.parse_args()

    displays = detect_full(max_scan=args.max_scan)
    connected_count = sum(1 for d in displays if d.get("connected", d.get("enabled")))

    config_path = Path(args.config_dir) / "config.json"
    existing = load_config(config_path)
    max_displays_override = existing.get("max_displays")
    # None intentionally means all connected physical displays. Touch binding
    # is configured independently and must never decide whether a display can
    # render signage.

    if args.print_only:
        print(json.dumps({
            "installer_detected_max_displays": connected_count,
            "max_displays": max_displays_override,
            "active_max_displays": compute_active_max(
                {"installer_detected_max_displays": connected_count,
                 "max_displays": max_displays_override}),
            "displays": displays,
        }, indent=2))
        return 0

    write_config(config_path,
                 installer_detected_max_displays=connected_count,
                 max_displays=max_displays_override,
                 last_detected_displays=displays)
    print(f"display-governance: wrote {config_path} (installed_max={connected_count}, "
          f"max_displays={'unset' if max_displays_override is None else max_displays_override})",
          flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

PY_DISPLAY_GOVERNANCE
chmod +x "$DISPLAY_GOVERNANCE"
ln -sf "$PREFLIGHT" "$BIN_DIR/screentra-client-preflight"
ln -sf "$DISPLAY_GOVERNANCE" "$BIN_DIR/ripley-display-governance"

ln -sf "$RENDERER" "$BIN_DIR/screentra-client-renderer"

# Embedded offline display fonts are inserted by build-installer.py.
# BEGIN_OFFLINE_FONT_BUNDLE
FONT_ASSET_DIR="$INSTALL_DIR/cache/assets/fonts"
mkdir -p "$FONT_ASSET_DIR"
base64 -d > "$FONT_ASSET_DIR/berkshire-swash-400.woff2" <<'OFFLINE_FONT_berkshire_swash_400_woff2'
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
OFFLINE_FONT_berkshire_swash_400_woff2
chmod 0644 "$FONT_ASSET_DIR/berkshire-swash-400.woff2"
base64 -d > "$FONT_ASSET_DIR/butcherman-400.woff2" <<'OFFLINE_FONT_butcherman_400_woff2'
d09GMgABAAAAAHhwAA0AAAAAxewAAHgbAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAABmAAggQIBBEICoL1JIKqHwuDFgABNgIkA4YoBCAFg2wHg0sMBxvunSMDwcYBACHiBYiiRG+K4q8SeDBEffSMiG0DhldVbdO0Z9O0UGL59o+9U0SqcIRwuHqExj7JHcDpTJvUJPGqbWu7rms70fpEFdsYMMQ2RP24ngM/cPjh4D838Dtid3iebz/aHfmzs5KQJmIh0fbQNBPFMoREKBrJUAmJ07dTktqDgi42387eQ5YQhRhBtQnuDfB/r6n191p/966+tlBAAyLp0GwCBZKaIMsUJVMz2ROOvQFBYZLHG5I3ZJk/VTN/Ve/9odGBlCzLFNlsSpTHSo5hQtxFd29KP9VS+/ec26ufWzVMz2ikSDMsy4otyeYAOoDV3YqCXgDwXKqSW/fmJo0gRLKklSFklB3kgvEsOv4E9/3zb1Nd/+l08SmoCypF6/W5Von2ME2d+rpM1rfqHEj2SQ5IJ6WWz47hFNI5ICtoCBBvndKxLClkCJ5KloNyUS6rDa8tT8DD0q3DRlvHsXM3Q6YCbQT70GHs2rXz2Kk6hgqYYN3qVnqePTb/nTnaTo0aIx15YaZ/oo8x6wZY92POHCmCaN4OAOx1ZT4GgHGxfwkAVkyRdLW01lc6pUG7IMnDHncNAtIA2hfX/Hs3APfYUrQPAPoKJDM+LU+sn5qDCwJSmDM0EJAXljjUGaHKSyCFVMbbZLud9jrmpHc+0BylqF6o9+p3+zC1VK1UG9UJar96l0arRT58QI6o1Wk22ELsdog440+sUI2qKbW82fj3TFre7wkz83jndnZn9slO7vgO79Amren38r8fft9/9ux40TbLCH/c8r1oBir/AqNp1ceS7DJOe4rTTuNpV/CcFZy+VYu+A6PrGDiMpuGgJdCBgQZ6l4EkCRBvYQCNgQozjBpBAyIsBqQEhkLv4QS8jrTG0Oo5Eff42NSQdGqmFgPW46qbgk5x1qfMoMd6civWTcGESpNSJWcNqsY6Nm3QA53xnJ5UADrkuqQ1rNDsbMkr02gYIATpDvsLa/VQ1EVjRpsWzGifPFoE9j/Rl/kVOnD8DqczLZVB9x9wp30ZDZaxISi4R7OLCUJg+BQElQ96T1vYQJA+eRTfmQTR+wcIbm0MJsQAZ220H2XWbqvWgFN3gRAIIs3NW8asPzS+dOaAEFjLUJlV7RI2HSyS44yZECMxBazqYEDLR+e29vcfGlelA8FyEwhBjWoWA4S6CQickL+lcx59Yg4TGiqPc/0FhTmulMUM+tJZdI1hiwxSG6XYmrioGHIlZjdsrQBN9lT7KgkbKojRM/EpTJIxAOtaRIFgQQwIakexuYOwwDjTeC0Iahhgjjbb6bZFRVmjFFarzWA2+tMCny/Oih1l4I0RjWoUcPhD7KHVyja8fdKGw1qfaKYSspbEcKWzdJ25YtljXLr98/mr3rYOByC61XMde1BYLP915rArLvkmsUmw6Nz2Y3uuft142eJIhytNTywaCEaypfTl0i4LB1qP3gXYEG17EjdLZ+oD2fBGaEH2FRHZkIJwxB8xMzaZD3rBd4q5ZtVQU2l6wv8g0eeNFnhAp/0kX8Leqj/pzIonwuxKTSy2MxkMnmi4lEGZUUv2n7kqMn9Ix+ov9PUif4LXtR9X6mdnL7uitBWvLdsWF33yTwQfJPpKT/NtHYqwsyCr08LfiWqcpbv62VfT/GJHk/3Qv8h4y23zXN3zH230kK8fFx+77WZ4a9ts+KnkBCBL3kreg3lGre/YrB4cssYkeqUqPWWi+3jQcO6yZy5Kr/20sEskFMSHNLbRy2iItj5jTydwig/SFir8QlV7beK1KJ7au5bsk+Upllgad7NL57cUz7tiWHoxu1Vf5/5jfci1qLa0MCYOBmYz0GXZyENaxEU7frKV2XUTxRu0BvFlw4JoyZk4pqSvQXtZnfWJNrLIUJsayLWGYQ0/g76hoMqmyiHSpiT0aqzIJ19yD2uk3ltvOca+m+Mek854vicWRfcFXqFteMib06EP+vJKg2eHdhYASFYEVGUSxD2yNoNle8wKsxF6aOxzW0zxCj5X4KH10Yz1UNLBW4fbb6fc5y+ydHHwAsM8Tn3hAUieZegrF9aELaGlZ/D2LlueTyAenU4MNy6lxp99tdWA9E/4tsMt99iqf4D4260T3fwxb+nRSkuvEZPHmp4Iq1nRQ2gd294TZRXfkS81vKXP8a5sNA8tLphsNBJbGAh7cA5AMHAlB9evez2HSD0lS7NPYAO6UMElycgSd7s+Gr8wXQnUB48ybTy32uv5Wwc9TfQ35H9Hc3OQgf2t6EP2a0eKJ48cRZMk5ZcDXnL7YwvALk2zZjyTFmMCPR1AS74sD5Nnu4j1GJ98t7RtCpq5o+zzKfAnUJWOnWif2LG+V7+2K8d+cWiP2WfL00fufSrlLzrndl8G3ZNex155TpeaUit2nTIeN8Xr15nrglcNyHfhe38Ws3pB85caQmZZzE+oMxvxSRMZF3jDKnLCqVvdqodfchWi+LzaYuNHaLYaK9xMgg+blU1BrZte94kB4wQ+OE52ZlaHfS0sryIhs9k1XUxn6fNZMbhxFmuMiuuxYXyYwHQMvxbdvyKfxGmt/PLU52Gx67l63kDmdk/q92MRJNkfF+oIo0lSsSSus9JVcwuQm1RqnoU7RJDF9Pu0WP9SBAM4l11RM/RMyku7KzO+UKb8bVdwq26Sr/IpjnLICcQfW5y4YdsOdqgodLZ+8ahmZel2+pzJltyGXIeZb0gkd2wG2mtL+82sYbPYUMUrMjNdf0zpo67IrzNnmKZ9di6kE3YlHzTZL3nvz+SCxjlUF98eD02LW2nxr+nSPyL6cvvGjSosXr0vCLyk2ZdVKpHVerQrBWgdhvb3QKpPIGMF8ZSsh5nmu8PDdZstWWRjo5cfQMJkXsiUkENvCyX1nLtixiB1hqGL2632qbh7hjmnvmwlWrB/Gq902EBijwSVEYnqGzmav7RdoWkbaB1llgioAdAegW5q03yO/L/KVmLWTVIUxuu1imJa1qSGM/+I3hdjadsO1/4QybjgGdg6uzcLktQ1gYAz19zuCdJNoC4EMbhpD59uWz+QrSrrBO31E/hX8HY0n8zSyKQ7l74SeWXIZ5ExwaJkJDRjpAjJ06OkNSSxkrYxzO6sYd1HTAmdY+osA+OBa7P7IA/2J3NOgvRXRvbCzkol9ATfkF7sOZOfYna7gYCSBugMaM03ahXRRvyQbihj8Q7oZ2CKpIA6AtYwpBEUnh5FWi1Jn+NYaSo380lsALSG5a4BIL12I9BhAx14LXuFkIAU0NqXCmN9lILMWXRtRoZWoBknXKLCQNkkEAVGnOBth7ixhjFXvKIkIzyzDjEhqwtUq9u++Qjd2X90zDWfLdoxUkRWv+3H6mJK4XF63g2Sf7IkteW2hFH4YptCTjmiKLRj9TH5dCtaEhxxi0Pua241eRkFPAB9x0KpKXnnWu2VT8z5b16X8hRL5QvpHGuV+8bLeCQK2RIvU0IP0Dwt01x7AJkeUPBa+TOHWJqEgoo8+0OPE0yPbn8lbXD8WGgjhQsnpU/XgqLKair5RWtTFlXZ8Ip83g7uXcwvsJz/aTqJ4t3k67EXQPNuQcx53h97Ouy53DDD5XgFSJ+uNDtWCTtxWwaEMUMb4w1CglHJRsNIkV4jUoykdpPKrm1NbTRNquM+zpt2UbJxzHkHLGDDFrOzpxSe2mMuNrGWTzePa54nWbOvGCPyRkoK21dIBdTK2vB0YTnZHd0nvMsFCS7Qnp0FHkwGKWuGbgvX+MimsH4MWmiQXdloDo2YfUXsZDU9Rr4hOknhLA1Luu0GQ/94uLXlxS212vKfD248pCdCyP5lhjmX/wKqbgt9S+YDa62HuLxgvmKvbaCQJuljAkGzN175ab4LelpYX59ecwbOVaMNkXeHJAZ17TWyGqyKFJCd8m2y/t0lG+nZug8EDsAxt5M800bD2KyYi8HYtoASAu35DiBmcMbDReGZeb+HhQnq33u0OYlLNNmke9L7enL18/ANMSdHIlpbzYssvAzSFGXHQq5LqjixUJ3j86SEpyv1Ructa6PIkJ2lF1PHBFegWcYOYPGprbM+0hMnVbxr/alFM1Kr27dmAZqzS7OT8ipen5zcOitvet948am3ZGhhg2wYWDmpeundzoS15J20YbMjkiNeFmbLriXLr01Fvgfrw9wFEzN5GTJdkHaWut75nd8lNvQ7fSqntrxgap2eC1rBdRd/P/cbGfuMeSB8zsmO3VGvkBXeSXv8rxZlRmDxof50ckX56M3qZT01bWUmE3U0Q9krzpRVKXOHXG/Ln+RBq3QnmFNgKNvnCnujyprKViBHROWu+rRFM7hrMTbrtPTo1vaPmdvSrX5Y3csnXiRIq7BUjKzo0QfWasq4l3uXYgiBZXc+L8XbId3cPeGJAXRN05/EwmreL/ycbI3aNE1WVt7zD1u7G/J0fVJGb22N0KQu2kupKDeLsnRhtsj9RQbZkhU8pHkWZfSq+0zyS3BnespOFJ7OVDFhPPZ90KxkFwflHARN/AsEIYG2XwDe+aZMutShnSybD2iXiqdm7dk2U1RP+b1gum9617M3Jc+463zMs8umKrQZaG1rPreYccVHvNF3dLQUsA0D88TR/Zv7i6+yL8+sRdO3f9Ba6E36HhMbxi6Nm3+yX9v+I4Pr//pf3/wor/ZYPon/ZZPuCbI3arInx8PhleEVWYVNRV6lmIDbwiIFmsy6RAJaDqGDFIpO2AaaG9uV1qFaqDF6+Fr74PX792cs53k/Qq+2SGFsSxICai1zxfs82yb7LkXlMLEqdcxVUwjSlU8ttTi823QA/JvZAKD5Xqw5D66DlJNwr8hhtIii54Jpdpz+4gAxVXHxxsJ2UJgt6tPGUswtyuwSPfAy9pcJVfxJkckporHqOZ8+/amSVakOsCgLRvtpjd9KPrvUxVrooUYU+xqMQzBCDuBDevymbKQGvqE1QXv1OWERtzV0gLXm7LxheYpcK18tXXrpMkLjipvA9j5k+2PPcU+8EdpIhnpiSrYU38PSqshiaezW07iGbJLJ3kX/09JfzXNmyLswvuupKXdn8EFPw+Tm8+rvxgyP89vtWvWchyly11TDhGOwMLcMMemK6oImqRd2BPSJ8sujylgkbeDlLlmwkVlFHON6TDF0PQFraN5EQhorn9JpC1PlmzEujreHfeXuboYp33aM900TGPnx2BkGlIDucXjtNRuMScQqRWOR6idr27cY00vSI2DQ+hurqoc7v4dwTmI37uKzj4QgtnVp44Idv3HZZI+xZX4ZTf3lv1prn7RLNmI0Y22fZheZO9G6yQaffFKI7z78Tz2pw2ZcxfyE3IE5+4BkkBA44wHj3nvzQU+l6BAZY+QaF6Y3vUgEBDHEUCo990fKsx0R51rz5dXr0FOHZNeqoB9K28Uw14TjTMRWts7QgumXWf0LMhJOE5bOHj1wWkitwVqC4DS7JuvSZbn8VVqDFrIz00sB6wUhnvbgHh45cEWFKlVH6mevEBprbdKOVbnPUt7PUzh7NzZxpoUGhl1LaKVXZev7oA+J+GgrANqX/b54mexET1nthUA4AqDkPMSobiEa2gH9BNQ1VFjYg4SbOf2/hPeUmouDn70EsgvHqjVIli+bzQQOyMJvPgaL5uaXAnUbkeweY/FdVrq9oIXOAoMJekItFnfWdBcM2cg3dt3vyqxrMSZvWX8iF2SnsBvDQyl8zjGLpu35xa1rdkahcwzcY7z8OjoT0yfxV6B732trJP9ixYXYzM74uic/pjIUFtfkRktTvWL89XjL4dqqw6I0XRLKCFheys9lvixs5ZcTG73c+/4DS+Wpsknu2i3PoXSOTaLI5BvuI5bNMTjAI8Z5OcoxFi5uuw8YJuXANNlOC++YFEl/vJEFC38PhMb9ODyzPlR+QTHozaugSU37iUIAamksTeut28ZSsi36+Iqj8BPGSepikbqj19EXEMFC9oYy5pVKNSlwB1YQNyz0gu2GWjAvrtOTNnnSPz7GsXqbJ21ea5WcAiVZw953WJjDWGB5gEg4xmnCFB5115lqRkmsxeaRbN3QowSsNTSyge0dboIUVQYxXVKkalVSEdF0uKnshHlwubmuD3miRWMckxUNhbVVQYrW2igNLUYq4qEN9hAVm/7VyPcSx+bOrqSgGT5+nEGfh/cd7qWu6EGCB2xw4bqP9Y0s1hr2IctpYgZ80CVprG8B6oRQP4TP9kNSSJ22LU0TW05XU4WEG8cJhzY6vkoRKYwJv+o+YkeTLbaYMHK1fAoEr9dE7OZ8vQAPjiDX4/uQeSaRSL68Z17PS/qf8tFTF/TEhj9gSGk5K4AhZeFt5jNVbGn+V8DnBG5a5X98ibG4hG/0QFqOfdHcKTWiaPr+82jsMGgDlNt9y171AhzrFBTrnaDH7diVaNpPApV+ruTajoH1i+PkVYsu7qcX65q54MwL5wF6bvDnq7QEnKB7gg8Yp3z5gKlmttSH5EyyLEVyA3Kt97SyBlTFR7DaC5Q5Se2dI8LOI7KKqw7vfUfmhi5JNPNYkM6f9Wrqcfb/rNjAw/JEaqgz4PO6sS9FrKKh8jfWIFa4Bq2gKysrw28Rjv+qWqldkcPaae6p2orIXWTIDh7sPnOZE0jocW02XzQJcyZvftl94N0Rp7nuiekR5Lqh10SnNGM35MpoKDJj2QZ00FGVZMG0ePwkntcNsF1Ew0D/eNCQXa76QW8TeB/JSR8orTfkYc7tpPqoksJFyjjHkukXtum78V7kIIndO6D5Z0mbgpWtvvQYvkcZZ61GSM0tL80SiTfWAl9zqJbpOUOEpAko01o2Sc8xdA3rFi4z55CQ55bjFv9ezwKa76LpP5Ks2Nb/Mj5gngs0S57qVu8ydObyCfxSaKE1KbILRLgWEigI8sA98YInwXIThDHQdVht+2YF16vnK1FBi6xVbbtUy+F3EwI3B6BnKYEWOORN4SJUzN16qPDu/mhipCmQ7o1yv9TsSaTwGHJX1I1RaMUC3+ZIxl4fmLGGrPV5HqeGi+DWNog+d0vJcV+9jIboVp0OHFbfF10DA3OUmZcZu8ysIu2paVp2TAzlMHun1KRzcOnTknTlUEWq9PwQVWQi+z7HgPPlRW0glJ5Zpzfg9QBiG+k5qJ89JAu9eV6uo0M0CSsiKlJDYmEP6cLYbtSMRefYqbej6bC9tf3FrvnAsP2Hzy1o6YnqlRH8Kn4C2q134TNyA2w0bM3pNfEfr5qITRvdvBljQXEIlIAF1nIwyCP4RleKVYubkP6BnhN9rlKNUnwOScEoe4um5akimrE8FZqB70DuBaH6TqvKfpxxl8Wy7OGJEDgTB+sA6RxD3Pl5xuMngSyakWCD7HEBsTYM0jxUfFQ2ZP1kZsazFr3GvPD8ZAbh8jhFU8SKP3tRXYgw3FKfm0eTxXaHOmNsclv6xe5H7zh21F2IpYb41DlFylrSjQRiSLIE4gQyy01xPQbCEX2pAvMS6uNPj9LYv2YpHVtbQ4UpEqamP0zpWPnjY3IswaTwcj7hAFy1lgaCfXiwOs6iaVNKC88cHL4YMqq03HiVPeZ21mgYONPkLEsIGq1BNyChAgGMa8uuZS3KB+f4oZrhV78+pxu4QRakUIL1VYizGrtet6N74vhY13oUeBTLc9eWe4d9qymkThRDsKumaJK2TZ71p/1+0sD3LO2lF4MVNQJYguCFagz6/IDS56FUvf9He0h4Kt1n7N5hd7TQ4se2jEOfKqi7uNEfGveR0kNr91G6QYXqqV3jU6S+oeOxRTbqpRfBTN5tP56y4gR0swOc6csDHauU9lLfh+OU8rF9gMH5wtbgbIvCGZqySjBNoJufBneh+gR07px+h0PMzbTmp6jR0qMkpr4OG9DLIHuB9aVX114jH3lUQXv+QE3VMak1UKBNIbw0JkUxmQQs6MW5DYKTMakzBISxwvL5LRJvpU8VKcXSbEgheRqtYDG0u67dtWF9si3nGOYftoG+kkJOsA/wg4Eth0jhcQnchb38X4KBahCIKABBL9dWagPw7vkBUpszhu4DL/VpRQMkvbyrRV4qZONwEE/HUMw6fqEa2GKM4zhmzZ//1z59U3tDhOpa39okPvbvnq1hldXGrxNL+PuGMdLZ53qcHIyQ1ZSlpExit07L6ceOcSWdkZzDXj5hVeOX4Ts9MY+GIK6oA3a8T8ZfgwziOqu0F3flzvSoo2QNYpd/+MI7r1avN1sPri0nGSl9CGrr/zibADK0BjvgdfAjpLG6PQvYtDdP/3f+HosTfoB3wrlC7gj/WCvg5S7j+N+nF1npqj5/ghLq65DihFYJKFIUkFWk4jWW+vg07JJHmqS6kJI6Ts+rafERNnQLkWaq3HtuSR1Jl9yPBzQFtUUcKv/QWhraDGCqgtD7j+Gl+tjwUF5RV16Wjy36d5l/MvrNSSwSbfae35ETEzdkaOXAq7/MHvC7nW+6uH3qgeD63PdyAt1c44cu6wFaiSk5/4Rtkf8amUqLgBQhdaWVVSWFp3JKj7C3x3JX92ePWFsO2V/lMJpv19dbX9ACKT7C6ablUiexq3suxRlbFH+YyfY/WHu1Fn7sZVKsT+np73aOHNWsdNcFZeZXYPh1Ib1DHQtHuUdLdkLudObbt1pbrvi73Q9O/HH7JVHgyaorv3uruNhaWFoMN0GLHHGpkhOP8AZA8jCD7smKbIdr/sZaJzUO24oPx9pqmVuypY9Y2Ywr0LyicGfiLet70a71HWJcGFek0li1e5ocuBOZi8w1Zyx7DvHvCpTrRivlIlwwlFJEoUMqtvUB3wKYYnWfXxi2ObvUxQZ0bzxpK02+6RK1nvjQ5NnhVFJAKh5bitWDGylZiGuLC55fHKBYnzfbKBxaZfFsG4W1K59Gi87VIU3+xhAFpGcJGBIgYAcuAByDispvzBuGZKhto4Y0g1x7hj2Hzqs6WdJQZtVM/VSE8aHy7elAdsCCLsRCG6iOgD5/VX6Y8cC9vNuZJi6+U+K4pcUyV33dwDNXLCXQ3kEa17reANbUghFwjdb2IbQJGYvHZYxXEqvc3TvxfXcDbJ1yk+tMTMDp49p4es91ee4k/UHFXdLNwHQU0R5b6ckwPuVMgd6MF0mLYsBw+pYo5rUS0x744+yDtbAZVWjGWH3/HzPeI+rSMTbzrDpJwYd7xdvsYcMM9RBNy1hicBlMmvgAGL4weI2dNAsorQD79wTesyfjDRwTxWA1wTXCky1Q32Kkej3AGEiOf5FS3HLSsjGnhc1a1tradciOgtb8SYphcWn1rmGQxQkQJCMARaho9MsBSuA8KU02NNLz54DTbPklAerIAaJpk2BwBGD+xhEJaDy1L0dRt3ATdAN5JFCmsO+poM8XfLCddVIxtcB3AwOkhY/phY8mwdJKzI9DmqRv/AouyH7MjcXuBRYTpv5yBxoRvAWxGe6hg34scDbhIdJsEtbHeATOwYCy+/C/PlQ2rSXu276ZrS0dJALT3D7yCTOXv4uEcQr+EnzsT+BwGFrbFvsMrmbaV/0+e0M4W0Jwt7AguMbWW7Dtb+cGhsQSl45R0oyvWPircw7gXgTtnRXjsyF7jt+bsUshxZ8fPnktvIYlF8NPvxzE9Sie00ZIyn1TrU78EBXwO6L5T5D3Sypfc51poWHbWjRJr/WbMIkt0phOuESfsAHK7nptrBhGqdTj11PO1dfYHeaUIWbYv2wy+VScY944Qk2aWJhdSAcIhNBd2Nlwyh+sSg3t/3AmZDR9FaT0VvKSc6/XP2aPJsjAmDByI8/D7E/POcQE6fhtZbDos4szPdo0SAvKGGhyPm4A54QKCOlq46K/oDA0xaGNCMe40NkWoOMo3vjjlDoeTiGVszHcxYiizRzOJSRWqBXMLfXjdzxf3bFd1UPBCkRoWNcPOZm1AAlBOCgqzAiBNFWOsVSRmrVJUcQRYWhP/pRJnKDiZA++bj+G0D8XxsGxIJsHExIeTD4RnAJb0yiZfdMFcPoMaCO5mU2hbMKTgyCUPfUy+mmCvMJb+cRMxvR1oAx4WYdC1JlY8SZ0IV088W6IFioI6idrWdMICOnbNIIMdKgbEGstvTsNioZ2TJrB2kYPMFAyknO0jrECPWvlGsSEZBUzKlTlixYpRdOlF9tUo5l3f7WBKZk3fRjJPHxgjCk5TJKDF6tvpbtJHztpvXVaw3V3ke0zZHg81s3urO6yr88zNA7VWn7/0fJ5vUc03ROUwPu4r1oj6VXhVQLdaKiD5rCRKoYMi0whwdCqq9vvHbBU7F2vtf2k0Dud3GiRImbDl4B7Q0M2YXvETOnIqt316MV1LltZqr7z2TdEFlcK+2c5JCync8t4so2xiqjSHOwlXjDbIS6YrTDtv+BS75piz730XoDXS/m6e5VlmZxunXYGNOlpramAIRGarG95duEmtC8+/PLqfRiQgX48y4hL4HhyGbk3+PZ7jLUIgLpSCHcopOoszWJDSFFhCLqhqxZPvOrV2PoVTRVGEzsLXEbssXlZ7JBb62+fwuPEBCEhgYyxjaQx5W0Mp3GAoBq+jMJt+9FYE94/lFRnwty3pNzgUhd/r1b+n0kTMFK6qyKF/ayTx0HCWoNCsqX6Q1rGZYulafGWWi3HW1NcN6vmX5TdN93q0p1vMzhgzrCoa4yjHQ2aAe11Ysu5BRyLwi7ZnaovTN3sElD7h+geGNKMnVPt6aek301SdxEg/vvqibfAo78rUuvXPitYPwN6sTvwuh6kzhRm42sEoUkTkm+y2Y4iiW2aPYaiYlhDihNzGr98zrFWu4P/X5xh+gPoHtWCzsUMpHCnsgGX8nh2g27Cg9maIF1A6eMGpIvFIvY1V3DGJP0kT+fyfBRMlicnYD1NGztkE8qX92UD1rfwUKYLTWf7V7+OQ4Ir61Rlck7TtZblyZl1U7tHpu+TBDd1nMa2LjEvdY7eQhy+ucQS3794M6RHY4h7zIHm8U0Zvwt6iEAbyDQ7Taf3Ef3VtFgVMp0zK88tRPJAScXMqsiwRjSJNGw8oX/apEeBWppWMlpTKrWcUAZVtt4/xzez0eMQV7xaMj7pBsX6Bw2t8n+eNGqVEir8+Ywdpmhqp5D+91LkhCABjm8C7KeijRcOjGnO/jSoUpPOknWUG02RU3AXWNb04O8NXRrXuSeIfEWa4qElpozzzbocFYAtN3IUeFkBQbGMcZ30scCNeniao+oYPtqQCMhKCMjAjuhyihPmLUQJDEzhGpo0Qi6jkLVpQsJx1xSgVGldvB0V6vQKfy1x8atxJuAMx/xOL74c8hxfGhPhXKe0cgVws63hgXPULqQOy9PypjnT7KRDx25qf3GHSDOVgQBA4VPgzy6av6rgIzsytS3yF/dcm/39KpbuKmOMN0vHfIeJl16O36niwLBmTz+8QaMw6GzfsRze+LNgRixDvvy5Sn8M/3BwNah4dQBs7Vmw6DspntPkflw0ZI9bGXMg18YoPoWzlIUlI9cqZYxRRbWa1cnytwKmBNMTftg5Fsrxo0DunyBpjHJaA5dPK61qEwQB6XPQATr1M7HSW1YtTXDA2H3AgOOEYr0JigC05fBXe0K2+su/78Z6qCvFZdlwRRYjk73DsVaJVCjAbCued4NhuRiz2+2ZydX/p8XLp5twaW6g4Xz3aUALgVrziWa6FnLYgWayfxj5dGza6o51PmXcqbpe9Ab1/AfM1Uvv7NzWSMtfjOQCuxPMk73dL5pzi0v6jtOaR8L4Q15UVEVW+Gv182JnguzJzWrX5PM93+yvn9/hng4HZuAJ6/+QCrJ+Mczaam810vmM8UwlzBV6j/kD9vc5GrbonQU9MXmYuofYfwnSvkxaWoeT8/HowDTbeaUru1ln7p6ltpylDmVnaMf+dSYxnXv00FLrunnhneqrd3azPCnD1gJ1fCykYpgFdC3r8aAmKz+Zp41y+VP4ftoe2QFQZyRNb9JwPvvUgsxQ2EsuFjSs/SBTozY8IdlmqRYIr/XRn390wU+2w1Pz+P20EPvHvWjp76mZL7xY7aqyTpkXi3F/trJ89Ipz1QNv2ZA8waSJ8VKtCzJh1Y3chwXRTfr8kPSoelpkxj/RPRokpTO5C45RRkkjal/3+tfu4wF7pJShiI9JKXbDG8Kr1gSpstOpKk2plqC9qtlI/HfftVPl09PkLFXMima7trbQwbes3Zf38rssJ4Y14kBWsrMnAO49RREP1dbzbRnHyKvGY5Ef+0CPNhXWZP1Mj19nLPNjIulU0NJEPTTUfvSDrNYvNfBMrhtTyhoZd1eomqvoU5XO/Kqk/gXvdCqbvue/ylgt5cFlM5DdjAUaiwuLhTn/HRZ4/XepySqYZxjJCWiSUL+ZvZTvuDCDtfKvYTmrbb6bkFztiR2rQTa0vr/braWnoLP8oH7D811sCn35WUFXz4We1qG8IZlBbK/FcB2wPjpPhNQiCcV2g075m10/x8MMsaa29XunfM+5ulx60AtOgWZL0tQXZBGEZCtXiCKKyVo0VgVDNdsyS1u+6Qdw3ku7r3Je5XC36XebE+j+8Q9WKKRG7pzbyr+SOq9Wtww9XEEovmTvYTVunrBLtsl80215HO3CfOr1ivx6dBfUfZap577sTP4Y535uATR3kGVkfRI1UU3tKZaPunnsdtIoViA78RFlwZWd6d1X4Xv/wpxzfzqYmD859+gFc/7hntZE1tr+T2PNPVjhtwPpexjhl53xwhYHYKUXQECah56QoJcF9IkW2sfMOkp91FuVAuolyagCEp6Adr0uv4Q0dEh+HR36GIW+ibhIxRWLJq3KiG+7/J3q/l5g5JXAHeWcWrnW1Poo4zUFYYTmmJS1f4UCQX3pEfBmUxP3klohyB/vm972pJ3i0/Wnfm2Vc4Nb17gRH8j+Izy39lM93oi5zRNxZuBVY3Y+9zNzKzQ1sZsk5L9l37QtOT4m5Sz9yo34DJOL7B3eaK1HB+bob9tNc1Somp/UxL4l82gUGNGHh4w9NP7bT/7rv/FRcGB1WLi//+Hr1Nz3N2fq8nTKrHSaTe3mPmzuBo1EDd9WUz8zLRxLDur381NLj3bNq1+wfZnNaiIafAe6eycaXRMuy1Xli0Ppe0Go45I0DVUUPqLMKMKv0jdCM7FyBAdyoXhyGANVUPvjjK38D+griF51aKGHz8z/FgkJ1IKAXzjkkE0RP3wO6A1aZNscmEIlve5Aenyr/GApmYuWupd/p8rwhJfVx67cev0nwZ9ZWF43STdm3IAJDKG/a9UxEFxePYO0wylm66WR0GDFGYIRUPHQ1mvt1dNf/TqaGpoNamsaoR291tocbcpm+K3vp8kLYKbln0VDQecEHOJCssoKSzlV2wgJqmxIQceG0SvZ1CY2yVCy2bWbd0an0ly4w+wuxI+L4+GNXmmAGzHeynTK8fdblldgSdY4Wt4sNfOvhyl4QM9TYWfpJImiNBGjXyyYQIYX8+4yZHq2ZN4s3eQS5tlkPx+YQmtbFBZ/A0c7lIoS3cIH1OnQyJJPxSz1TVEtvd6e3tRdGtYBrcrXTb//NZs85dy2WZrAlUX0lt3XmVWju3E1T1l0zU5tdq51q69WB0ZqfaX++WpdVMaaHi9Kt0sbXVOzzv3MjaQ32A7xDKhburTq4DSPqYljRPp27Yaom/fQ2MMiTv0f+/8HTvdEkFlLeWWL6IM80JoDN8j9gcuDlwoqbqBFfGa156pmrCJbapcRjozJDnUmmKjr5WEVVfPHeptaN2L8Am6+w734+mUT2euJOdPOg6wVZ9EUQxD9oQY2yqJpDCJ9SsPIv6b4mh2+Q0UH86kdnibb64O2+r/OnSn8oDow3xsxdT7FsKv6vOxR9bjIoHUEjtnvv36wlSLmy+bBL5O7IfIOXD0Xg/gt155cJTo39rwZD2RFdVpw0zhRPFtwzvKgbkC3UI5ulKfvu/xu0NBHo9u6TKCLv0JWhnIc/R+PrDowds2Xs/RsfVjWyYGp8Sv5iZfLwOzmkLwl4XuN8Ko9Xc9SFW43lXNaQMTKc9+mbwkQfu9ehVgYsqihB+8ZmAky4A4sxo3d6FBNlQtWI0/KeRr2E/tIHxfWo/tue0sQ3NU9V6+OiBsyawp2zac0ky5+RjZVm2vZD5En7B2CmO7sjBegxYW1fWC8OG34kWL9g1Jrs3AuSzZ7bWTWEXrgnKep1gPka4k6xOC8R37pXvVaPqbYMdS+0P2AwVlVmtY46wQE9ECQZE6jDH4r7ey+H8a7Vj3me/4UTSCwQP4PlVZQzFzaxOLD1q4yv7/Jal2RbaV/iEXIRbuz7MoEIcVDy71H0izocaUrFYXZW7gwb5gXFU4DsaY0g0yMCtpy0SFvll+YlMV9dOXVhjdhXfuxOL6Gf1keg/rRvMs6gkVPPw87WXj99v3Mjzf+qGQyAOiFUgr3TfaOP+LTYdQO+T7hJQkM3XJtONpZwXHXE8WDyG1mrALnX0gb+JmhfVGkG1ge6YY9OMnbX62e7cVM+8xd/GcnhKy1HSELfy2ECdDMF+6KhRiT6r/dStuIRNaAXIBA47QNylqrAI0V3bvfNR2ZRsO29z0Qt9RcR1dWJHfLQBMNcyQzT90C0LfMAmg9Fpm9I72RWMdyVbxxBPIzv94qINupudE/85Pq/7qkJqdhTQx6/3vTTZLMq9sNn7p5KuOOEdCr6epdv/C1DPQcSIiB1IJZJ0/Tf8r44xGQIdZn7YMJFzsCu/SxoORrmb+UZcfazF3gudTXW9PEa/0Eiq5XduWY/tgwYXzPdpJe39oIh/1Zyv0OO1pT2owV0sL7pDac3TilRbdsTKJ+sQ5ldUk2rNexwEPlz+cPad5iWBp8bx6R3DzKLVXXuzKKaKN9X3rVAf7jL21LUfdbZPdSd7HbdT52RH9s4q+sJ3V3lqlTuwgyW0b1U8iJJ3tSDks94/YDGt3TnTQa4sVyIBuQWgSZ21lqz08ug7kvi+xxO82W6SQFBZphRn9zgVlrDyfZI/LzXkxmALBlLJ7Pn83fHx9ARAsJkISdL3VC8JlORfLtp8tWlIN+7Rl49n22N8S8HzLVNmjUdKewdMb187foVLzuq5vhUZoa/+vx7ITYkWhxOr++SK8li5O9W2KydjVMfuf6XH9bGEzVy62cc012CmrkQdFO6Sy6MkfQUMiKWlbV2/yhF+iyCn7T527KTxAcWhfND3FvC/vwYAzrhdnALRrBvNN3Zl+TJRdZYXmRy05bvL0ZRlzOLt03zWPV8i9i1k5yPX4Z9JXeNGsMphsAZcPHxGKn6hQC+SkSugo6tP4Qp0kgfbXAtY1AFpFOF9RiL3WBZhxfNgC9kRk+jOyhW+QeY58Hxvu6BS/2Aila/fpUtuEByGL7ELpAmhW70xc1cqh0Ot3HwsdRk8hyAdtQkBt7wjeWttQ0qp8Vtf6klIVfT8eqHtTCVmScdZf/aHeVyz+VvxrE4jlJ0n5ImnsgwMs8EK09IuiIG1URgQuq573aTBMm/TKlTklOyPYoa7GDwh29ed+bP1zW0D++mTLbdNauVWjeR1eAyboc+W+csCuL2ejQ5iCKhrY87R8GALmRxrAMnIulfoBRop78Ph7f+pZfWQ6QA7ag6dPhH2iOmI9m0rYiTP7iUfyNdBFeC9G0p4EJKEu6fSlzp1I+XhBVUMSD64dzZpm2gOdnF5G+/RwBWNgrUj2jzaJzRqYCzMlt43FFVglvsLRi7j7D8iz9oMvdgLZ6juEPWm58ibPp1W4ioMjRFqjlGWQCKNGHzSMfcKM1qomFsjWO2VZuH3sTPhEBop58PRInm9SftmfgRy7Qmvg+chLeiXJFXW9jVtLnX0PP0nfnKfRThSHdiHs17VCQT7Ti52h5SWxgsZ7rlYk53l0w+0P9E+tlOge+jz4wDcm8ahgoHAQix0xDIcD/6G0qc3zRrj7a9EZy7vXoa5uPF/D1mZE0pfYLpq+GfeHsV43o+F6WsBXr+gBCsbvkcwDtMPmGds0WRA635UR2r1wC3419GQQE6I95OhzW/TyCJZ0MHpKskatqvNEnsk/EbVr5OCNlfKSYNqj1zOGW2Bbmr3u4nTNTZHJJST87+Mvo8pSrBWvgj1f8tQz22f860IAeZ1RdB7fmEelT4kf/MIdm3QD/d1xyl5Pt/W10xp01jNAw8NTuK0xmvTgdpeOcx7E6CZTxvjrlsieXVUik9wp/47EYiUPqoQfAEe3f0Ao67ErdUGnRlk5dtEUjwsV7KpVcmqQiAb2VECIkkL3nxfOj8qlfE2FTRdpyB9E8t42f5RdtwdIHOoLVKV3eXLYfUfRNYR3JhdSBfy5C4i/FbHjttADJHZVHTDiAEcKQl9ZkDbkqX/UO7IXx0SPkryvqUdiSH6P2PCcnseVdmbA51eCWkLrofKnv9cLh587wpzPLUGNG3XgtB9SFW/nLGfSFYVs0nV7B4AQrGfcpTiV0b6DmtFRGo1cHZci6KvVFJ9sNZBbeqxDyv/UgMPsHYWQk42PYSOMtjo/LtNtBjDaK2Uh36yv9mmmsDXU7Q/M4j9g6EFll0Z6YVJJTs8Q+mL+CnG9eL4a5P68R8llWZDr2YRTJRwKgsEts89egSRDMhIXV3903XL5g89VXcEv5IH08JzxBsgsh+aWVPemLhoI5O5mjOPGurFw46xTxI5vBEkOhvxXWb4QGehpj4izecs572JpLUIJfVwv5rBTRVpwfbxL29YOiPWKr9F86LnMW8WcRssG3m2IMjFExY6fnmIZFvCu+h0/5tLI9UQTtOV+jkdXMiH/GjWgzLzN12MoypspqZwyRVphpnTQ1HZLlYdd7+G2+hYSNMJViWTpZbkUknK4qSb6KC05whEUDnNO5nzcKkGL7Dg68gycX4IYPlE+8XFMl1rO8HAAYaJB08QPiID/xojSMpCv4Mt5OPjmSaZJzgGyiNkFAy9nEovl1oGmgDpvormRq3bf4bhqdtWSJ0CSdzHQyiUcknU4HTlbQaoQh7Qyt9xeGz2viJTA3gi1dNJEk7rqmkLaNL5ph9lUyazm0avr3+F2wDhBN+bpCSLXJ9oecd4Msvwxn+V8jnBcTn0RfghjwA/S6flPoM0FO/z0u9OONvDIQOH1SAiaNzrN4WPGgmm4pvsFrVgzOLw3kra8PRT683vTJrua0iKq+lOS56dqGhYM56b2pmaeCedsXzfiyNvmr0u+uES0payarXlZ3lotnR7I31nzGIgCwVYILSBMRq2yXN2z9/+pV1a8Tp9L1WdoNdDSjHUub0N1KGxaTXdzpEnbED+psbwoslooqeWfj+mxoEDNGhS32UbS5ZNa8zFH1F3jE/adVN2sDHcUlIk4GFsXIh6ycBMCzaN4pPnG+8kdWSzyNFvQu3fK9yNfEV/GDhs2GKRavNRzdt//22ZBeu3k6wXLR8zTF5/KPsojroHgzC+MWFmZwZ2GxXEg/GFTVrs4od0qPe9oC/Whg2DOG2kMrN/VnCf47zNjI7U2fkZncFlzgRfY/HODwG1aVqTOBUOtV6Lz0tQfjHsihx26XHDWk0fQh+hBhQm4RAKwV+jlPcpuh8vduqQ68mvdhlJxdqAV6DWAnVkAmr/2EVWJgBOFhKWg6DDcOK5+GIYuLxEAcSqJPmT+l71eG/MKX2BvBbwJGORM9BPxThKHsVqOUmpQ4HNpKS7cqYrL5ZSwUC/LqaN5rKSdjphbO6W+KomUbhrSASh1e0DqtGIjkQ/BQMw1417dwptoPI6im9EveQ6NL+3FQBOuoj2acXCvrpMifSbUILX6F/i9yAoHNJzg8h5e+g7mtkZKHgueDR1y2nu/r4zckLwOnjUv5WBvx0qpBa45L7qajEWODH6VCXcYL0w/YUy+VWI2BXGYkRq8qEmgn2w5McWnXCHX6qvTLOBC9j0dhU2dIiLMnHZZj6bARlU6kwWT29AVfl9xQe6W2hPwIuopYNCtHoCBwMljb0xDCJZC77xu5Cv3M05tW2FiVv4LAkUwcJ3LHTQ/AujBW1S9gxAZEFUNJQw/iR4mu6Bpt1jKF3+Eifs9t3j6tym+nMUQHMvoJKWbHXBLcHbLHOmsiK5Q6CvVklZ0Qf8TzS/06TUs8eRPHE4DsLPxfFYGQQVMJ9mzMCMKz7xcPKMYgE2mCdBHPk6pwq0WLr5RRcRDOLNPf5BRTHd5/0sQHNY74P6tIimRtRENj1TbEi9sDJ3XvLChBEeFJE3nA3nwvt7np/XgvsXPJWodkuMW7unk9AHql2eUuc4Fv1Yzhfy2dx4CVUZhV50UC1d2oBGWTZj2GkIgEN2ASTYaFwTLdV8IPuqflU6dkVOxGCqmSSYJSvAYjcZuuzib9TbBVWaBH3QGEGPHRRP/ZTTaVKVIzUBb0bp7KJuSwoUMzj3K1c9UMvQ0LYrHG8nlENQuVh4+Mk4Q/4sxhIfrkuDxtI7NvJKwGxS06cUAvVubHBMm3vPSgpVxujmciSlYaG0Wj+KVKLw3MBjRTfhqP31wRt5UM5l1yxG/Vd81JmsSehXky/pgIP4nyxWULjMg7PukhESOZUekMVlsyBhtivqvGhMPh6AuHJFjozZ+UCmxR64NRwdHviMp8TtUo3NtwxwcjZ0lvtN3uJo2iw+4qBR5bPZEav5R055MRpaZ/MbH8/CX0NM6+d2N8RC7nMCB2Z+O0oDaO4Za2kID03uXEFVPQi//i96Qnf8dJu8GPMOcR+6PeTbt79TfsqHg41m7WLTMjld64c7yHMRkWJIAcjjv87SqfEcADdjyvZT7ShvayWn3+LWRx3umqnic/6Rc0/vsYAdu50jwbvcpR+8NcPEdLzC8URw6mPY4q4GdLyvaTC3tm15FB3Bp1UwlGTJvwKZN9w9Xh4/z3pGtiPS0nIF3GJO9QXgZwpQGLhBFu8xZl/ty4/m8Oj9+DnzefHSW4gN7BM32nmzKGuGs42lPTf2ljwIwa6s3ab7+gJUMn1sKd5wX5dLJMuAxfImpGS5BeMf/4dmA+a0v0C5w3nab1/ssTxwetU3tY7e0/9TCsIsMCVDU6Acv0JT4GvvfJiINnK1H/tlh7fUHeqnr21ES+V0+VmSgVSMTnzfr1T1RiRkmbkZmnJ8REFQ/zl5nYiKQD4zoRiQ7fwEiTovGH1Yw0sC+O7U3bh7XEzMogKQZYlR20xg70uwWv3R4CoYT1ev8gQ4AM3uM+nfORLzd5vLbdPx1Lu63JzRaN0IVos6DkFnqkSohWmWFSF/m3ruK9QY7uU0uEvw0hGRpRdBvLJW3qekkIqrAPIh5XbM8xEgiJkgkfi46odYB/6G99wiWjWHbfJK2P3l2gtpUmN1RbJ7zmT+yP7O9VHoCu6g6AIKNo3OGsLmYdy7dJkJ924on3TV7r7wd1O/XIGPPN8eejRcMZ7D8lw1mqEZk+ofWgsn+mdjPOe3FT6NOslIBiCk2NnZoys00M3C1F8Wy7av7IiNH7BVR/5szVKSnVZINtQOzeCkOOetC/BVtyZkgm8JMsZYujdEVulAhSljoNc0QycoB81ZN4CRcS/Uq83SUmMQ7XrYmqS4gkzvihZaKPDm5RYBIssQXCIqaxBmhNBQI2n1MZiT6Wg5mMWErLhNl8xMEr1kIwxSxUMYT+qljhJu1wA6MGPrwc8A29KQbibs8KG+sGTcKSTkjmD2c7swD3md43deJBU8mbE8fHDckSBw1l6keSqr9CEwb4dYWckZzeBv5/P2hnUqOisamfKLGo/eO8n0b41bX/yYVi5kvw7+FIq2hmoQgVyHGoChUL2QVHLMnBxYe/yJa5hZnI5ebivK+Xa+7PtdVV6tPoXKqn2RBqzKtGiul+7q3vuwdA4lbk+je3vqsXKdCtbHi2Gnskw9JtRQ0Zxk7AqB92Eu3AVbka074KVlHXMdMr+lRiY8F2taSdB8Fob9UdnmzAxmCdbMRgqAvZ7IKFfUR7A3iT9scrhmsFtljiZ2pGpAo/x8S9Ui/5T1Oidt3ewiBnsOCmZCqyFJjQ3KB04I3pEt/mI/zxIknO9nSueNN21JzG35gmqAOGZnxrhjLpJJ3+5FHUsgt4R0UmLONMJLm1XdFh2oE5CCXUPj9JtUTJVHX8YLKkVA8Vs9iYaPth7TBjSotrqZlzlIFcfEHv49AzmSjztSQkLL9PZze6ri2buYQOM7iTkMVqsQrqOEkfAg6F5wn1HW+2Z7WSt85ufLp0urQk5uAGPjeNyS2mc5jopElNQpVR+VD8jC6IYTSL37DZgAR7OBFwv2KktcxlQUXJASItFIgs6i2ybEk6GROMKUuDh89uTIO8qI+5Xqt+lAinRkTF5LmKW4yGnvafBu961rw0Hd8fL/r2U8jeXN5YempP5GQIyiuRArjuwXWcef8hJNvLWMQt3u+Yke2b25+jYKmHdNJdZaA+TUQHEJOM3a6dr1HeKXYrRLFf0s59JYywTKSfZfEF+YK42jRxyngoJ6HrVZ2QY5R0H7moz+XGvDPT6CnNtzRYwMPTci9jHy0bSbHMYAS9jA1u7ijLkJo17rSn6kv8h4wZaFT2a1Vm7qLiqVcR0BsWK2bFcGoWRWbOkQhXHXp48rHFH475PuQAm48tfh8/LNSzGMhtnEVjENy62C5F+ouL1X++zfQlYpxyzS3rj0Urxzh+/BJ76jzdm1zXd7H7YRMnfW9H7+BxM8u/GWcu2nq8SDifWnH1/YRAeO2dmAZvJH3WuI/KFmCniK96d55x1Yzpr5vp89ORzIGuQNI3ff8v6zClcGvXYT7GN0EZpIVRe2NEvPiNWwoNgXERrnv0UCVD0fvL2v5l4fQ5+zI0L+lnV1zaAytxq187XFs0Ux9RwWMvkNzAKuTqPoPyJq7a/7P8M8HGQwiuiNtVSg928J38/UTdaMJrnXHakV+36qx5x1nk5fXDR5FDImLjixl5uK6Mlr2B4EaMOoXSvK4r4rlPYAABoh/XiR7/QqL713C8WaNQZQkCVMlCpMmuzxHnRvf1zqD7NKWGPCIlk/hMWMbmVfNvCXmlg+3LFVHlVJ2D09BtydpSodQsSXh7Uzx8Hc2HudEed0k0fg2tRJ9iEuFMOhcvUf6w7tJ/ttl50pl8r437SOTvg0QTtHRxGpwGcCsl2xLiObmMENZgMwyRYRJsK9KFS2jN0OsX3fx0fWL0SVc0hQn1VZas6DFkNrcxFixINLtd4Gba1g40itRVa7h6HpcD3f+FCYLAsaKF5MPNkccIg1GsEP9nnc5scdt/VJ4upv9CzXFSc8BpldiDuCnEFIIYdvi6LrgyTePcU2XIUo3j5y7NXSHp5yVZyjZH6f3vDlwREbUaRqniXD7LCuGuVcHh6eWOV9UAudFtzmPJwSyGntIxYTZP5+D62fr5Cs+PeiG4DapBDi0HznyDfoXYo8SebC1/NdPv59gyHizQlvtjEUkUZUpMs8VhLlUrzIJFXmn94FnEO1IH5tkmseP1fRhsES8w0MQMEY9XIHQydbjVRGKM2uC4qyzHYEkaHJaYB+SRCKHxLSNNBo40mhvzIT3LZqU2Bs7Nv9NK4E8mpyT8EtFo1dswEq/BMX2QqEKojS4JfpVK2zrsgUN+zUPiFK4NSJDqlatFyyAapnNgMCbBhqJodekap4jJyMV7KqjoKhWPLGdoGcDYGXF/UZ85BEvDOXBg7J3VDFr7AJv+JFcE4WkNR1Pl3GMsr9C/Qpq5x1jbiFFgUmmrrAe6mzpO/3t9HoV8eUpXt5yTkpgSsQUrvO5MbzbH8Vw/L+o0RYz8l0BCBDJLgKTF2lBbgHw1/WSby4ZEKkiiJYq3zSZjTlbWaPQkipM2yQz4GikO/dgHpNMAl/oPuCpEy5LgzdI/rWoOmj/agW/ZM2nZUiRqr/stK92Vuq0txRHAshypKLU1/ngOUWIcfhUnLNGmwrwcJHjT/MifOtScG048nnimKPFdMOnkO2KTNqjN+stTWNa+iZr1Jmoz2kQoErgPQMZLmxiIm/Azp5IXSYJT/vWQGEERu0fPEO7LZeXaytP9GV5GMfZNVKuO+JVK/NMa1ZrL2oNUq22+jaLhiu8WYbY705MspAwu6WtlJ6QwH9Jx0e2vZ8KitMbJ9O4KbqNTLBfBL3E9Trr1qBH2l+GEScNjc/PG+nhNXKCR8Fhy/dniwFoGDUigb8dyrRYwbVxthMiAUipzbvXhxJhBmIHiY6bI1+gGLYprJBCXSspFNdKjI9s8Tj4Dc2U5xJ/FtmSO4YxaO+CuqdXYUCAPHxjuEXkkiD7Tlq+yMSU6UUm5OCL9B1haIgj9J8lWmRBHJX+udtn9l/B0HHvQoPXWP77lzH8zxTUwK5adxe7bcv7zyBWV0Tj3kEhuEw5431NQSTZClglRsbTbGElRUOqIcRlaGgKE0n/FNkT/5TOBzTSVIn0FTKP/0zc9LjmKvoPf75HTxblEUGXcBpQi7YxecKgRmEeQ+yzcTho7P1LpzAb5ovqSy3rZz8dH5Ic/pppmDxiWzdz6i3lmmUaA4VHbSeMoiW0gGsamw9vEEryIwvke5UiVvoNAvh2d5UGH1qaTZfB7mBozDXzbQdclpA+UW+dJhjQ2BgudUYMzp0SU4K8ZXxlsJrQFIKNAa4ijuq4sdJFGLoqI3BiDnR5dIeg0OT/V4OMtm3fp4v8vdSZ6hBKzcHIFT0KBVTTN7AIqoZKgiIKNPeg8TQTsw6PBk7o/o5QERQTxf/kogeSYWlCWXwQ05zsV1lm2ZmUHd4B7OKfqU/NJjXLQD8bcgD0cNJAZtO89d5ck+5G4aMwDlDNPlldICmPpq5gpYjRwFL3hiudjwYRIexo/gyglJSVremRFSQGEILcWpObO2JP8lPsQwkjMaTofm1A+opyeqwMYCKEj8oOYywRErw/KDQRCol4oeuZ7sdNXz0rrWHlaf2zZTo6bm0gkvdba7Bcj5Ox0FovaL8uSsMwExpvAXHYjBcbsWIhE82NuQ2YZSy/KKlHfiEYudnXutK/7q0MkZFEGi3mIeoAf5nv/iejJa+DugtLzh1IktdVaqHI0rD9yOgXBY+POxu7NZo5Dj2HK7Kgfl+TMj32oUdpClbZ0obhCyWbQYCUdMBYdmImUliC5KWm7wz7FP/yB/Qar0UjhHwZa0Q+3BPW3a6sFF5CQzYURIfERuCSmSZ1PmMntztG9wW2O5vmHIyZfhWw4gecSkqwCWiYvc/Jl8GshW5uDcbGz9TVydRxXBTkBG54H/+lk+EAnS/YptKFFZMfc5jnvLZV8LCdeM5a+sJ+mvhjrLPzX8IrbTWG7gg08IA7AeRL4W0ccud9WYo2Pstb1M6roezjZppilSMhPSxDlYYH1rGDZV+rqZMtvdgb0k90+OhYcAuGbVe0Ro4Q3eNIqq+o2Tp/hqNJNWB3yp3F9DAo5FS1gyHk9NgrmnuTBa38iFyELnAIZxXJY3fVEKhKlHvmJdlIc0cYGkbDEXWdxalkyHFHHDkJDLX7zigmRZBRr8LeJcw99QT/dKvsfesZOkxyXmYMfzxZPOLcHjxhoyV+cv1lC0uhk2UhYstn2p/nHIyCTQ6dtITEGDaH9zebQWcNSixxMeAtdBww5J56ZEjh2l5lZTfNySvhyBJngMedlk0Zi8c55IkWzhEaThGedv+Tg7WQ733j+xULGpMj1Ga5wOdX6jweFeWMZuq8zUcJLGPBU/e7OCj4LkyA1MtdGCUu+PXUsav0yYvToHlacui9ngDIwO/M1MxuZNtAOFUTmGg4OUoElzEFoBN5wFjaiWEBhtNt2V3UI5JhUPORi5KArJIWzTrELdShhB1L3YLNjpNEnR9TlKGMY0cm2KnfbSQLBY4eMParDPUlXlibYMsoKGd7m/vKigbPPfz6kmjCKloqNF0fyJ0hxiZsgT6OQayI2hvLeNxfe/E+GYMLFycgs1J5Rz6oI1kdru1JQCT2P9xt3A1XNhSCAkePngEWvSIpPoRRCIlq/DK0eEocJe/k9M9F2pnvyX1KNoTsapmDimAqusGIc3RQaSIdogL/D0Fl7WxSXZWnNruZbL0WwRQ+ZflkMnCmYzovlxtWkfZo4qDeOdo92V78KyWvtKGAw2FM4TOJeJ0IYiPeif98LcqNW/Y4iEG5evo+CBRQj3QbhrMwCX3/xUvldoT7+t4Hxgk3VEuOZa5rgQkLQBtvgEqFr8zsSJccBrMk/w4j0aNeX5eodvQtebTk4NbsqYuhieCCBjUKHG5Chx6ki0rPglAwjg37j1pyzN6SRjlmNCeeitFiiPUfNkXnDkklQnc8hTCgpM4nqUtPGYCszpuj3vAp5qUB+IDWVSxIsS5tglDZHqx1TJtp0BqukrkmKLpOscbzaQr6Q0sCm2fBYu8QQWDz6TkL7HEH2Gq2ZBThfVOmPS+kl2TWEEsrMMJ4nSAIbg39UQL5jswJBfwryS/JvGGL9IyonIEiQE/oUKBkcvV+MqI3Mj0FZ7qIK3VZtAQyfZGJwJSGlzin5Wj06fbWiNelITLPNYt0RHWWquXM37uP7j5FPRqaLs8rw700KGAlsiet8tWrnYpmE2aqLHxx1rCGibxwe17x2fTwnH7392JRLk+Ky4iB7DxzBzfZnGN4SqLkKpVCmiTV3kvEdWXkHhmAOnQEkPLxDeT76hx6OW2kglNUwnA5rKThAdAsykawsIrnGhxD2/OnrOXqpDqteKJMh7+IDRskb+82DNWmW+KXGzrgR3QP/Qh8kdjuSi6vdg6NqSZ8YqWg35aV0zBncNobE0H8wKn6CF4kOXSEWWVyC9D/rdCADkJBaW6EUA8ubEoakWSsXZopy+aDWIHGEHNkak99OwDp6xheguzoYRZllJjGZ/rdSexaAfsJWBkXkW+v719NjYxn8jED6Hfe45/K7wTMfGw+clc3fRFoMmVG+EOBtbjOSIxKPBDG3rtMqqXZ7NrrDLuNQI24y/49NxilbeGTYb7EPMo8gxbQiGj4DeGagCBdtSmqOrXQm2icclDEsQAUpnAogzuWz8UDbQiX93ECbT5L4xBr75ApjOph3u11Zz7uqN8xMw4drpR67AsuKrSP9JCJxJZIkQaJSBH5yQWCjcPEG65Wcs/HXfUw+SWjGyx0FLX5zdRAn4c7Ur9XnNhkCJIEozSSGCDRiHCFxRO9fNpzRRsx007TaAjwwmC13z1KacJVOhlHTUuyk2XfLCu6RAAm6faqsuOmRJaRG547aeJBC79KypEcU/7WjO12cYOptauacDvqt79L1BYI+fQtuo68RRsgbhGw2ite4q1cNzotdOI1fp3p377rHo48XnR1Zw7AHVXw7EoSxoK6byGB/GmK7rbCECu94VQYfgDdXjdKVBffJ1wAPDGIHNGYGwoLRP5i5Q7uZVclK1JCqWGecUYeQSgy+SpTwTgn8mtsEHiofmtZOmt/W18hZeULZxldGKwM1oSQ3gQlmwkC6JhkM63r63M+RMcrFy9ZxYYTc85UnTnfNqfbmn5BUnCOpOG+RINGkhkkTFe2Io+qg9p8/h9B/hi86RZDCLHmVytxfM4KNZ8X+nIDiwSCSLm8sRTJTWVWsS71poiNfDZmUeUTj5OzkagURgvhBhud+BZRkeJQIEzpsIV8NuNdnG91mNzvuoGtBpX61Oet6KqLUu8XGZEQCR7uJaIPfNH4RdZ7ZF/kQwe3agFTOd3yLqFdqECu86U7icqWs57/a9Et4QqznK1sMUUF/M48SMAxE0KeLxs2qm/2/h6+qQZRCCBk/e32+QwTnBPegUovcKz2rOqJPf28Xk36ehheM1G7W85Y6JY9RNkAzbFgTVUTAi+8zviFGWsvEdArlzuJpK492PsUlCIZk4D9piXH5/CwIqdcvohY7EtLHectj+Idp4zbimdHS29SfFM1PI/XxtdAp02hUgV5Nfe7we5s+mYlCwbx2K8adw3NeLI47MjKIA58Pk4rQGDjRhgyqqJcc6RpAFdjICdUh3PDAu0Ke9ql/nHkN/jgtab0flsOxFy/g1Ovgz2Fv+5ancunqCk8ODeITBOVgdxO63qEgiLipUDVlQLmzeE4syP+OW8ZAcDdJyY3RD0Gm/t3Q2GiXgqiYiuAMGCoIKW/BceWYwJcdR+gEcgm/HUdqq9qjSqpxOwkIjNdfCARTHIJgq1mBiZYNrhNnco4KPlx428Y534awDDw3bfJF7Wiu4ZOc2QWEC0uIqU40txnMCjQXxVkYiSAuB9MUtCfiiaQZ7KbHwaR8H+7d4UJM1ZjTyh7KR02UqVvBRISXZ9TFzh9SvGpxtxjg9u7l4pcjjK0q4RayfLn9gLpP1EzLg2C6MT2suJR6wD79QuaSxYqU6cknfSl3Ldtr2A+s1zP1C2IHgtOmJcdvqO/5XpsfOBK8AAQH9C+HWHdwr4P7hYEOAMypd3yCwXnIVOOqW9Z5ILwNY2pnt5lhBmsZhI01oQbWjjjXMVF4ayxQgL+F+LGQiED5QvGeL5Ey82LCRXQPTl4XPYFNjRjP+nEtcxxnieQtvGwJp/inj+zX0bGciwn1dWwcUxhLAUX7eBoC0UfQ6lhM5AvaAAaYxVcDRbr4lUt8wq6GZY07Dpb3Jc5V79W19vxftK42KAQ22fXQWRuOoJN49Vdzp3DZo1ClEqCV6ga2QDBTOb83+75ODDeglFTBjIuMBYQsHx/cOJmdEq4o1y2bYxy3e7N0npkxG1tQf3hCZ8B4ceU8XQfgPDRqwFlLMUqylR9y5IsEqAk1cQc4MXaJtfD1o+c9bw9oj2V2h3FuESHDxROx2w0Ygj8EcAGeyqiobhWKt95VE5fumIGd/JdxmHghYchEXGC2XbhgL6JtMqvXlTu1XcCk9+TqbRRTutu2UrQ1k5q6DRidbahW5xI9MgJhZhssDHwwVPPRoBqKBT+CKZhAoCH+2M/r9k+i88X0Z7CbsbieB9IB0ds9j6wnVqROSRj/3joo8eswMqTOzAE/Z9Ke9Przh9boxxRVzhvhIpONQVO3XWlKeJ1jhsfHxN7Hs6ngsGJ9pTug5SfwEsV3PuLdnOR5nZyDyAuxsT+4Z+xzqlpsfbi/PHpaMJzxFhWX8SkENxFomCshZOkETBKwFRaHtNPNMvwEIrM8UDUb/UIK2TiOINIhhrroASEoXAw4+8vJCimb4hNy0nuEuuEU+xQoOTHeqhITSobGQeHSPMI5ByyxcsT8VUIqi5NmF1nnRpwGC52lmMfijQ9l2PWP4mqMhG2GI0PtsW7cH2OQxEfUzlBMcSHCTVQvF5f5UT8vI4P1FI8ybYlcmOXHG6hq28Fj/m2SqZqXU3Inktd/LilkVrcQhbUYiZUOsmT4Avajx85EtJckZw+X3hE/lsAQRAeg872YmmxsiRyksXatiowUVXK+uJWGecB8xnLPv5rGcjZtH5brWSJowPjvjNacSH1onS1H1FNEZC+3WBIZMLOI4yTGyCYdCGge/89GRKUCG2xAGLjJ4OpNhUx6ghTeRGtspvjIPKuHTIQJMXsNM/ieEIeQ4Ww/MowdEEvEb6Kpd0T8+bTGQuBE+r674ySxJrNfgpABGF+imJdiWKVSGht8GIXpjVXInKgr7qm33hM1U6RnjX/Z08eMvN/qEudbThZay12uTK6fo5VUgQOsG5WS8Y/XHg5syVOp7t/AEyRwJYWTCE5R8hSS9Lub3EB1GxdzD4I7CdLtUcTlyehjjJJwrjMQva57RVyKjbKbHRUuwmU247urOoQEaQxhMekTR9yzegzkL56EZzbriFzWbrhGZ/NvFA5X3J+L2S7MTIqgEKoSLErOIUnx17dmYfrH/wqUprRKsZ5ACJzQE6YIBP7xY/n/8Rw6YNThfL2JZYiMllQiElwByQiEKzNaoiNQIhJkwMkkgRBkvIDLqYaRE5864Usx6etqRKo08Aj9mLXB8Fgs1KIEx171LRvR13Ai1TtMmO2OII7IviGZcHc7KZ7/O5lm6rldt5v+QtGUpRPbq3L9pqKanbCxSeJw9HcFclwG0l0Jnp0+MS0563SPwisbLPb9HOkykRSaRSGkDgg7/kfX1xFeM81P12AqRWBKNLuvLCIhCh6hELe05NDRfGI437idVo4QXqWwz0TVkhJiz5/CdhBk5VqVzdk9umzOUab6KJBpjPs0UZkoOdc9LB/a9jJiRtghwAjrNsz0T8IwAp5WieH9GG/BYuY7makLw6K7Akh3y+ZhdRg+ZjrzSTuojwvzGuHIIRKFEHfuvVJuLQX81cRoXM9jDhROhF9KCLpNT52OXcBQ0AdXC7Mz+EHVhDx3J2Fw8H5FEqYP/QOjsWccvm3wvrJ6jPOIHV8LIOD3wO8jr3bOMWQLsE91A4N55jPo9DeJTrR2MgnYD97DGkLxesx1yNwYwOV/T6F3/BDnIR2IS6qxJsbhWA0WSZHN8YPo6rTfD5vIhMGx+BX5SGRbJCr8jk8iFI7UVg4X1D0bFAwHnoVm3UDU+l6NJqDIUSNbBSoK8UxXV2Stz4hsEMFp2vnT5KNUQSDLgWEXBAHDNJ0ZcBvv1rmPNRPZ8NI3yz37TTbMZqZCmK3AUnPGMruNqJWVJbrXGK0EiSgQwknY/p84ZLPf2ZjwpnfaBeSwpg4v/BeLxqyBxkCkDycQ32yUhKKKScONAtRmJMWUh3xj/VuQ3iJECJdRTJywZasOKsvWewZj6Rqc9Fz9MAKhDwaLDszKj6REzwDDox9YcwV4D44u38wtu7SRr1wsdmmqCtnfHtDFnI+xlBksAozE8fcoC4Hjre8Mbnscw22ynAUDz8QUef1twgccfh+FyBgn6JEIZRomZaJG5tBIEytsJEnI78ZMKAOjLNh78+JNsWf90Re0qEWC4sgT95Obbavwr5AJtN8RC4qwkPtZsrHAT3+hNy2omMw2kUQ5oXX4buclkSX11pWFkyTFRCA7hKAZBiqHV88sfuC+ipAwkYDr/YSyiss2kZTeGlratkp5wfl5nOkLidTtD3CuoMXz0hK50SrYL/s88Dq9dMlHLLi6m9coDhrt76vvDhn5Y6QkymBHwmkI5dP7+InvIim7R6Xr1iqereEf3SO6toWDf9vp/GNmPWpHTZ1Tky2lUf5YiDmW4Tw2y2OygWyKDdaUBnFavSDyVRIWxyX/pW4sMDsh5k4O0J6fF0UgBGXcLwnBaX9Gum06kAFQDNgW0uK4BzV+oHZE2P+X4RWL0yblktMqyhT5TD3pGlaDa0q+NPBWMgrNIR5GS9E8SVlvuUFH986fyl5cv3UnlZyt0RqzyBKEkFSHncoLVQVUR/hzuSOd5IyQOKRgnh50E1XaUG0IRwKcKDTqBrK+uisuATgTju+x0DOkioRCC11vmiYbpP1VLedlNzV4MAlo7PtCqkJv+XqzCh8OzD9AGLpwom31dBeMhvXVCwRQbEBYMZTE4aOIilbyT8LV2QYX8X9OFRFwp2GUzKcZRpw96Yw8dnsuy+YS/Mpyub+qxJHhZsIVOsh09uS9JlQzLq/ohOA4X9msU3/WLe+JxMgkLAKo2YD1BPCMdOkg1FmLDMBIoqoI2wkmAlZSLa9wREBuEix1Txpyed6u2oqwdX6A2/jngaV0fdpZFZNHVgiNxnszN358/KCTXOHUUbOrL8UNxJCgRkwnBD+wYAqh8Iy64IomSWxCIJQl+dMkUSRJRCX8aG3KtxRqRGcZDIQeHgm3iBdAHiJ88zOGG2bCOM6jAyB6Fa39dI0gwR+CeZdZknNDvqkI50BT+0ROvLnb4eS+/WCaNAUegmMj0WEGZOgxaek7CPoF5PEZ0VQoZDiednVqrRHpe/Zmx9fNm2h6bFIjhyUtzCDmh4sDiLu+vIpSZWQHMF10y1lCeOZNehQezPf98J9o4xmsgjwjLb1M8tr5DUWMl3yPGivboarLvg9HFTdntM8R5Iy5LGUiXDF1+aOjXGg8+XoQKZp+HRGgwEONjAGLKcw9Yll82OBN3IgEDAmNdBt2wmaS6NIU+wtFJnFK5Ce00kAc62xWMhoYpAhSU3QFZpN9SnxToH1Q8NNi2/CPh1Pv2dZ1pKFra6Oiy9jtziyNHdV8bLC38BNu0GJOCZB9tNpFqA/1N/mFS9RE+e12bTkY2ajlrdrvh+qP6FMHynB5td2lCg5O5F+hL9Xlz2dXmQSfVhI40oTcEAJVH7urcTmW9FTkJo2pdsnyxJvo3C8Rzdp1jz9G6orw25ElihI4b4juCEg3ib4jM2UGX0610pA2lhbDT0JLQc4jJyVoCKMoBYsiaBr+3x8SoXfucfjNdAlqXpQXXaxP3Oq4VJ1zdOSUpUWhtwxm7viIc/dY+FX06yM4Czf/azSThQSpGjGYAuLS9NDPoZokO+6Mne2ilQT9ps0oBmA/3opmin2SNNDk1C65Hn+Hkow5rVmcgoxurgxGb0jfHG3a3Uik3uV33RqOUMhWoxgbvwWPz4tFYL/Ss5CWw6TFQqyv0MWGP4lqwF2PoqU5qmgh6nhmmkNqTFn4w36BgzaxVLGcn8qPY6JOzi6eM5SDV9Cr4n8mRvjyRwo+G9hqfpX+6u+JwXKT/g5pBImQC2CJRZAzriC3YsNv7T5ko16/UE5LC2WECZx0jY8dvhx3wOgVF4XF8n7hdIBqaBXbMb2f7x6U22plxn5RlZBnK6iJgVin+JoSoh8aawzaYHkkJtNVo5zVPC1hM6D6AFmQFm4E7wMe4Cvxrssu2AAA4escg95BdxsQnNJR5CLbPdMpM6rLQSnSxq17pztzX3tbkJM9JppsxmJFhLbEFGD3YG4Pzk5Ip9fA8v7BZ34Bz7CPlhHZZNtAgtok9mpBgSpudSRK2FCcyEtS5+dHhh0TBk5D4kLFZoTCo5SDgQAykmb9l/GuKVgniWU340apX9/7jeCmxWhKQnf9qjkx3xOFKA2EPiY2ZKVIZ9SqSV+FnJXUYMUmYng6oX1iMXB2sIosxU36BQEHwdzqX0npKIR112QSsGCSSMki43tu2q6t8Jk2mWrfSMXY9Pdv19tUM9sCGGrOQkr2md2fx7lhnw2nZ7MMVqSM1dhn/TFLPsQRipqDh0XbetxNlp/0gXP/0ACP2uvH1Ow4tvuQa34NTX9DnozItRiiTxYTqD2ObdP7dJtGENXcOqj8JoJZ9SFnbvQ9JGYYXFBG2uENdxJXqBIn/1PvPYbHlXq+ioohK8B0aB4pMjLJsE9nk+jFXy29m3FLC8IERibw8lfmxYpyiRGeYe0KP0qZ5OmSM6ojBi9hRwiERCRm7TyNcJFL8RXKAPCxnNi4sbxEAxLZJMyO2Ls4H4qPHzydVg1jHQ+poVAUERGIWoXl5Hk2O9Lq6/TDzC91A1ZRP3PI1omRqjRwxItr7/D+qIuwfHhLX2VUSOhDAPjZxylQs159L4eMVkSqp/yi74txr46+CtKQ3Ro+jSGis+BEDZcOgUBhFFtupFeQ3Thi2DRO7dK8qDZ7+UH4GM+PEoitoQquKZ0+DsZjjWlX1dZr2SZxGMURFA8rriKt2YtyF9xL+CoUPV8CS8olcWUGCRr+nELSorPjyjRLCxHMVs932V36gEHyFtGnCfEQgqM2hILZqAW1sjgkih9ibRZNhknMFYeRNgQLCQ01chRF422D8PE4gjRJ/9W/UMPYkPdshxo/auJl8nE2LE7m8df6WOc0n9olp5sn0D686YnoW87d24Rqg7JnEKK883wD8yIXysXRtKg5onzNDbZIt9wkyOLrODoaGBLGh+cx6OUQDSkR6FRN2NVw7NDc/fnU9xHp9wq7yRPc2R3fV9ALwSUyl3eKE+X6o99OLFy7/fN3OxtyCzmcYQJGJun/0qbbFMryHb3XkL6t6I2wc+J7v+MfzoJCeX7sqwld7J6KSiZnBIBsvwP8OA1JHKEYBmgPkOm+NRfoW0yc2cNpYFG/ZbxQrty5lHFcjXYBp7UgA68T0fkbR/EXMpEtL6fRNscATdW9YpY2ZTOzn2edbS9IV4kb2Q9GGoIaGT2JlGeotfmKHCK482FsS0k8LfePObpqpOfSIGxFlmH/PEklf1BWFUmMbWNOpo9MpXNos54BxmkPwIROt4YYGmbeVMiuSstFary0xhz2tkVfOHbDUnr8nuCjP81WftZ46sZBjlitRomxbRJUvUjiq2AVWTkPq6hC0eATMkEB4hl4yCkoLSzFHsdXEwiqIEPIy60R7QDnnE2XaIqEn2MKfgp9IPx3uZkaHkD63vOjtDPic8CnWJRFLPi+MvEjCM/OgNf5NyeM0JSX6BehY8jPB8w0qnrPKLonLZt6FDYPgEGILljkZALfLHt8p0rzBTSrAJSlR3e5t4xSA1U5mT28cFIZ8s7oJlETGq3zZ+lcZLASPLBycji58pPB7kZWq7PPctP+jb9XiyayYVIX+X2X6b2+KpNWjkhwgs32Y8WHHANYUZZUP42JQtwf+0cU0+RdMuPOyEKlAgwrF3u7xNMtgysjemaI25Fo2dOY/z7iDoC1eYrTXe+HQiFfU6GF2MopWbDuztOA4K3nv6yE/Cbbr9rFgGR2pQhfhU+6zGMEdeHUN/QJHPr0IUywOzQLvRkuWlzuo+Jn5c8siNjLO2RrAP9HhBLRqqfbVlsKRVAIxpW0olMjvw5peCSigefesshNNwzLWb8P6vtMNMlRmtiYUttLl/HoJeM3FGJVeiX0ApvwCoG/gDr129UfOGJCM74okabpRwpMwzhgl+JFASftGsQoO8P7NnyZGV0xQNgkLozQT551b2iV4ttCk07lADhPOzc8f6qEofeR2iDazN2zPKLPDK6fQ7ebdctV1A19K1weh6XhjFzuRdqtX+ESGlhO37t5yYRmyWn7p5pzLN9cAc8qFrMMvE5sGUO98utcaAM92wsknOeJRRDtUFaEsHDKMk2P+Loma9xPjua1/rs05Pm+MsP3ug+0ELHX45riXwl0CnR3DitFkfUehzZfy5j4MlM5k5TGlef7WVzab5mDHWLxHyIfFK/hjCJhzoe8fXyhUQqNBWGBSHTdtAZ/maiz/38AZaLC6yLlkBF/sPwtr6zmNyNk0DQUZVsGl0SI3QM0I3cXyIsv2NPSUguItEh8dmB2R/OE5PhfJquP37FWe4ag8tmbvQ75shn3f9tBmJj8j0tbOtXm32ldwimo7JkHHtDMff3wOfNZP41GB/zu/g90ztWPJ94R+vma4BoubeLXtIcTfQMUc9tk8G2qSIB+Tfec/XgZVk2Z9nPy4I20CwyIA9LYTN7D2cxEbHtNTD+LEcULs/rSWf/QBD5BMVCuXcJe1l/wdNb60zWdlha5ecj5Sd6OBY84HElWpCGp5b8h3w/YeXAArUjcAV1cPUF++ew/Q/mCsVfvjk0qb0jd+s/7lbOWjfmtb++tAcplqHC0kHxtOiugZpFXHK5zxn2CAeqtsTf4B3SwO/In/WNR1OWHxG4HmxgahK/LxTGaL5Bj0EMRJKAck+SBEzQQObsfbtPNhr6SL+E1IMoHtCAo/MHdDT9HHzxgCz+BDOeVP7NkH9kflOZn1N4SlC11j/ty/KPVJhEuWnRA9JEACAlvAhPj0S+4itzK3uOGF/cfwvAx0QZ3ylDRp88V35MIjMJAXdfqAnaaqnIYNC9A+9+uJZS+Ov6GQCie+fPPc39WOcp88kB00f5Lf4zcZFgB3q+k3aW3MBXbPq7u+7d6f2pgzMvkNE44YcrJ8o6qoeuSYO/Hx+4mM8NstarKDw6hF8QMm7ZzSte4wYmS52GhsHbJrnmNq8pv0cB2npShWbUyTR23PGti88KRSzNyqoAdrdOKgCg+BDfGkUJBq1tGLYocDq6jfawgZNm8S3+ieD+vaq5yMqdEt2ZBixSlmlpAI0+NFwDtPyisEybOiv7+3MovNuW9juifDetnrzp0OD76WDxn3IXrvfq18StNAtXeiUSOWTqU+9FVWRXjhznHZh/9OFSvu/aoZMcq37cRU1KPiU5Vf7tw/enG6z/WVZZ5YXIBdC/xypIc2piMqLwUQdyv6EGudXSEa3H7zXeqwKycYidPpquNWNl9TiyX7/wGYD1C7zOPwkzhtyHkvNGo7RNffwHVCOjoDWbYEWmwCrbZFsc4NJv0P3gOU8RzeRAyg23DvhZJSQv7h4RxKnLcceGabJVQ4L0uRtn0o1S342BB7Cc/igXnvOeEFnkhLhTdcAI7W5cVA5F8BtBo/rpwo7SpbDhj7bC22fxLf6EoVDWDbZOSR/UNkyE8m0HQhnYD+nZpe2om55w6qbC1BdXppOc63d0r7hK2voN9C9j0Hdi8CNlnu+YaBy4DdFaRiBE0lnBf8rmxbNTJ3sVzepIxQKAiQr/+TAz1lvSSijp0B7igwTCGAmImQTeEvT76JZo5AN2IzMjVsDObTeNVDKZY3+aCCIwCo6FZbHhkv9w9OMcbvnN9aSkhqE7FHG2e7JVw4JGGaid7F9dpFGD4m+rh3YGjSINYFjd1EIiYOMpXch6Hz9dpox81AIkvnpXbKiDm7C0QX0mdXwaNyQHg+Yv4UiANqxDXFqGFPKkjHsNJ+O/9rIHhFIzCKJj7PbvXoS6NXTa2ojhpApEVOY82CJk3YMPcZlvpiXsjiDYhKXrBq2iJywVHVngjzv7EFD1NnRGl3SOGB0RZnsgFwP9/dkzdHPeNHviV/w+BGE8mX/6fc6NWCDOcLKFgzS3ex+AE3gkUvceZztjNGX+ZrMqBhD034CpAhlaWKnbQ6IdYYPpN/HQeHaC/efYro/wXQDElhlklbRg4Cl1yeJtyk7UwZfen9DL1xNiue5a8gTmE83o1cm4zjX24gD1mcPW6M6TkJ35SAHQU8xK3LA0v6ljvurI8Mi714GJ6Z4ZIm+ermPFDwUel+exgc7wpveHl9AsNiwPsNMeaBnCuny62QivHrd+rDwW73h+1rtttcJZkp46rGvH1oGlAocyYKoKswtwOPRP0YSGGikEM/iJiM8RzlrHZsan8QyIop+0rUVRc3AQHZrzwG+QkThVoF+ohRaZo+DJzi3BhlbxyvKGikLWLJQgavBwepeaFMaMxf+qkCVmCTBi9mvR3MJlx4h2xUcAhCm3k13vbN1KzyljaqM1YvkTbzzSw7jJ4X5q8UGGyNaxeFprriIjqjXjifMvasSytJ6TznISncosUd3FAzgNhP9TzopsDUxz9NnsahQuNdXiObYBoXdIjVVc8GAD9tEGQD44iVDUaJ8Gg0wHfm/+YECv2DBK6kcrJJjlt+YCXzH7rCGooM/vwN/OXmhKo5N+oW0i9sNOZAz3FqsYwvl4H0Ko/4xkUK4zG/v/y8X8szz/TqxfwsNafIWGD+K5fOK3ragnF9pSuDV8UNwIPJvUegkcUY0ska6piSRg32SQpXObk2PatcVCmIGMgZH+HzBIhabEC2DbzHcrP6EhAbFKEcEVxjwNXPkzoH/oN+F3m/JLWH0PZ0/6P928tGp6wfp/WXy5/fuLLAX0th06s2Lsjt5ceCEHmfV8DwFQaSIdoB//adagxdsZAUTY7OPkvjy0+A6Mw9zGSvomLzXan28+y0iEwNtle6aqRCjhY8Xq2pQKW+hfT8esCrhiO9nYc2KYWZT3XDFgVb81smlIMG1rQnPNfDKl3u+E0AnEz+wVECKX+lqAylo8U+r5/MLcRD/dLG37smTa4MrF9Ng0A6VdfTLV9L0MQ4eIEeBZiz+hilYUaYw1jCAmYx+Pz9lfM4mIgzHhIXiqNpTmLsMPRHA5m8pMGGkCnMAojMZNfhld7Pud1DhvRRwNoNKCsnoEMje/6vmqM+5QXCewIkw7spoqelRDHCxp+h1JqC8XfHC5cbho6VdYhkzv/GsVfUltcx81RTg5GMRTESvU440br5QvNzCniK7oL0ftzB0Vjy5gxAiaRmYmzSZAghe9/Y3KYe0YdJshorP0FhW7jdzKn9Vk84vppSyXvsZ4rWwhRO9V/JFyLqGQbQuLk4iQtayLg9W9k9amubdjqKDCm00rAY0w6vsydXN2kmxY2F8QUV5eQCaVuT40eOoquqifPWqTHYJktnQ/v84nIGhceal2Un3X9EnKSmfiDh7Hh/PEC6Xz8wPXPs9x0KlPVCS2O9Qxyi0mPCOwS0esyC3ShGHkhc7JncmlRuWShjrYzW5GrskQGAHcX0qwQhKFs+o9ORqO2nZsuwji5+D9vhabA7cGwD+RL4c+i1EUwvRcStrHEpeZFC3AiUxxup0g6+Gmcfq2h2gVm91IdiLYsVr2iOqCf2/r6wiFG5JaoleAbrZd692vR5o5R95vjZTFent8Gl6YNvbLLj3vG4Wf/HxEp3MjWLmDlbjRssb9/H3WacEngygRGCgxlMXCzMUH7HvMTlUK3InprTqSgRsKCX4spMYGAQ/zOOz6kNyEDNwyEaj46lgn668QgzV63xpx0G0v4GyMVqJflxj/CJOCGuauOMsBsGt1FEzMDOVI/vLQ0RV7xUVi4UjowYl/8NRz/QzR/v9O3bFf7jOiMPL5XqogttNDJRtr1R8sP0Yl9QrYYfsDGwOelJ1b44r5yfcPLKur2YBLIveC4XIU8Tu8NF55ry99OuAbjRMPC6QYYpKDqBj7U+sWdcT1Y3AKq4Uz35K7q5NHxaXrMoCS8NAedptX6Zq5ei1REGygsLrPc3nZhhKRWJkEvDeK35MbW/ZItm2KUSAkzQT3igNguHxlC7+Z+Lz8RcSxzQDTqYaFCBvF3Asp+DxLvzfyvvmSweSUdWwhcD+Dw8MErSwhhWeuiYturd9KUkmFIOeCrxkdjeh6zWjhR85Kw0Gx66hNdgRBwh42ffqIzaEfYdMt5PD2SmE+s/OZdnJ9pQe9oO4K5kR+j018n+bDayQTwyXpaTq1jk73S1XtSw1/JKMSDSXMu6vCYpGNLEgI5ZYUCKmdYBakk8VKRsXURscefWtSfww/TkKuJ7/sJvBs3CThYYwT13bryTWa581uwPImuX2molx40BaHCZEWcall4nMMUPauB1HdEON7l4sObwkm0zP4NSWl6IDfRUAbPduQzX6e3mNZqE/QoNOxPSUBpRFCqiC+00EOz/x7U1B3CoxcoOfzj9N6Mfwa5Q1lgAMsw0j4TzkxIG9v7Y0tAFhPYM1IUkhbb8qD8keQnP2+S6qclb8I3q1js9WcmcYEhTjaNkQgRJmOi7k/cx5YQh6WNK1Kpw0kYDaY1UGuz4fZSLFrExLjuMbBleaGSE6P8Z/hIStLzLxsZMcz2mtBSqCuj4gRvFscv1S+3PimCHYL0DJjmR+yoQULpnP/hZDaeABBUWQOLd+CEKcSAS4U4rVgfP3xg0f85T4Xewr41vszor5ydPf83iYfaju3nTmsFIITu1YAAyzeCH55OMfmlWaX+rs1Qzj8/c+I9GXlwIo9n3M96zYIYxb82srL6YCa9V2zLw9l8gXwwzGNZkamYYEZMF4gcbhw9LL/wsDAy2/ZGyi3hF+poQxZxJAgpkerkfxUiuW5UL6QPp+vCwnm7cosmFML8Sg+S3g7kzNhf323PmKokT3DndHyfQfMapws1Lu+SGA6szp4VDbjD+IoU1NniLlhblbKMtSrn19rg5esbY3YKYTI+7p8Z/arumm5jex30OBoH6obZpW4pNS5VjyeF3Svrm9BFI2UttlOxU73QNI5vBgEN+qRaBrB6FjA6sV5xyrrTrCo7Iwg3pWBpMNw4vHw6hk72w34QwEjkKZNK3a8M+wUf0DfC34WKKia6CTA1B6EOrBlLWfcJMy8SesVBFAI3DQ8DM0Dkfz5bvUBfC38TQuUM5JA8kjVpAdSJo8koa7SmBNQPI43DFtpRrAFMGDaTdkAZLBZ+QCBBixu/rU3YTsiJDPeCTfJrjDBKwkxR7leGmOdh2oVQJoPFbWN0AoZhQcb4AtKzbhdzHn42x4t94qaPBaOZrAyMrGA2gG8f8X8rt1lk8TozswObKUxZd7qMLjjlAPPowic7ASMCk/AFxtfxG5UZfoEAUQxlmc69CmgA2ibWgNjVdkZAPDRFiTSNoqaj8CSfNl6IESKcwU63eX7BCwQU/C6ws0+rmLcbz+WkODUmYV4YzmCacpEPiUQJ5AnTtk8ZrvYaHNiDbOBR36ROlQ9GkBL+FUOm9oX/D6FGRx6Zvmq+pIbCf8YBIVJ8A94jRDOacXny7orhGcgIzjNtNPDaeZX/8jUxdeyYuZLa4pFQC+DiV+I9Al3BLAFJBSDawGru19pUYHdYSHvkjjFjlso7bqjqiLEP5+OsH7r7TD+GqtNRZWHe2CbqwIttPCA4GCiw2LmuCtwuF3uyDZzZLD/NZ7Fl0ZiLTNP8saglijCLIxtkcZgTboUFMxmFhhuzyUex0YbkbQygCw0jCEuyxAFgYi9wgvDSsdd6DmnCGLVavYxpd9O+QURCZgapz8wnxe80GQ6SxFGesbYH4n1Tj7c+krRVMAYKRA2sQfdBk5m5OOWgZ2npO9QRClkzlJ1R2nEYiecwpIqQDCyDKdqIImJ2bFf/3AA1SqNRnnngUI2ZfHKBUngUtGhNalQ6ReVJjwS0S0AqMuYMfk1FXuGsZig+E695IoU+idjvWbfCmglJeAMXsozM4Coenc8FS2cZ8nj3lL1CERQFJ2w1sxiPtWNN/7GEu4XKZGI3ztjLNby0HPrS4L9aNWvnVvLRnyOBofHwamIutlR0FRl5jfstq3OXpNvM3+z7FBTsOwcxYVh3QrDlkNRDHkz0MkiYPomaMzF6w3Ul174VLHDaRspi9MRcBQTOJqu/PMJ7f5KzY5V0/vyCmU5OzKnIK9/PXijus/RkfantegBt4h+K2m4yaz0Z2NgsNfcqbw3ylzhu5dqm1ZGr8ODHglP7lvNyBYQqcfxVs1Q+T67j82HuBOCfIhxljzDKDvMABN5kQhHFoxzHbacaN65ZiNialE4rGmOzCcxmpvOKXinir0n8F31g8fz7YIgMhyX/FLT4aIk0b11jwwNkeagUZT1NxMTMqNVXAfcvkxn9KKJYglSitY0arBGeE/2Ye9rd9YFz05AjAnnioCkTDnBiFXBg1JQjbBSJ4vPi9wi0nlyD6xWKwKV+TYCdDE6N4oy4DT8mlo35MbuWxA9gMB8+cRMQmwD/h2QgF2ECBoCLHkJbC+RHH/3wBfBZ1PEPhsUdagQ6+mnZQ48BM8ErUPfQHnzQMKbChH9+rsFSBfpSbqkF6PQWVXA7jtT+/+8ApQarNMkDlHPRRz98H/gyuuODDOCojwNHleNGkBgYHhqHOdEVmBP9EnOiuwxOZW4cNNIFoXifyeMH1gSlgCAGuiSPn3MPqzAx0gBDshmiiCYsQBzSggWIZ3yDBbiLtyrS6fZ/SUTRx6zqseqesjOz9CGbsndYBqrDMtASeYZsxZDhM/GQKuwQ4VOLHSJ2ch07RJgIsUNE1wqOFRKtFGNFxEWlWBHzlwFDEYhvbpG+yI7sjb6oI9uPVaD9WAV6WF4hu4VVEIhGfU12nwsoYwSgSaQY2ibNV4X88M/rZ9b312iULC9EvTMeC8bRbi8PdOVEksdPiF14XF2M2jZkjc+mCh+4IdGU2DFUsPe2/0dA75A02ZRq+Fdy3UbP5n8gn81WalV5fHZCNnlVS6XqO9NDYPt31mUWOpvEf0fk1vJ73m+sxbdJh7HlKwRrsergcdYlOQvCZg/GFw0L59AcP0fKVyPy0a4tmW2s/72enKlZt4I8m61cIvLQ7CRnU1a1eZep9GA3zftZ5xhWkD2QbCWzi/pyTLQrLfl/G7tjTsmJBfPfHAM2lV/NCZAUqx5IaPYAZA5D0Ze5vj+qX/4kXaN358AotSmzC31XTZGnlmTsYNSzh8A0rJ0j8885snLVngPUhtvehTEs+dObK2vRnSiXNXg4uxzuVRNdJpIEccWW/Lun/WQOlHf1XTXBvYUwQ2qdYyHZS7MbDQDQChPIWD16U5T0jc1jAwP1FzvdUwCvt89zJib59+5nwZrZODZ6DUp136LF8t624P+fQD7nQLhcf+MHTn89B+3yWAnoWyIsUdF3gg3KGBt4tCuu7ZL5t7x6uOnxImPKLtX1sdp2U1f9AGzWkrwwUVl9npeuktP1EnKSr+9U2rfL7f/TZrfsvkdBI6U3OuDY9ObOQ+PbCPa7+5b3t9TqmOQA8doXLgs4HEWZFw5WcLmWv+PBb1tywy2ErTT/9XdRPmKVC7isoTBCLF+wpKMtxn8kVUru/Nw/8fnLg3neSfm/82W2DF21HNS8CKNltnUa21xt7Q7Yh7QGuVwGrwiQOprCesn9Ov8mG7/tyvmSxJlEfCzUzSfstSmYw8U4kdk/ROSe+PbSdWf+rSl/dxNm/zLvvUvY/5buZkrZZYijBztDsF4U7UBJHlOxzMqla432doOjsFnDL3ugfG2RzpHCs7h7HW2y3qUrtzwlIXL5NVLD0LPnbTZP6lAjKkTgUPdHSmfrL8j7OPDxJBnaBXXcBn1kqjxXEz+siyxcQL6BvHNn1wfQ+nMVOcYgPGoF9nr+dicntINg/vAAOaCrOUiVrGTgBIr8Qx8woSM2V6wOF6ITXO3ML8gBCL79B5yCapJGgdiTwGmi/PpOc8+QuZGyfebkUvU/3fWt6iKXCYYuA1UuS9SuHxLaGOGGqPH4Mz97MOWECcTCWp1ou4xLqcEpGA4RsRnGNH3sdCRbK9DYObnRTP9G0WD8FEUndC8KlMLqKIiekVEMasop5iEWSwktEwDaDQt1lwTszj2aDNWxSQ3bIGz0UAMX1JAjqq3pknmCsnkNz2zSrqVmH6TBYFYKt6i2Sg2s1qFKu1CFGlItaqLD6sA2tfxY1EotUOcmfLonUiJLmVyJNnJyecuy+gzRZVTYTJsfFjXmRsqyYGIMWBxEbVDFydJlyF1kCNIMs6heRYbprDM96tSIKdW8zQSLQ9XMXA0GHSHq6WqtaNVgO8TagQ+tRMsA5vImwtKLXgsC4BcFams4cXDx8AkIiYiBQUDBwCEgoZAgRYYcBUpUqNGgQ48BIybMWIggkiis2LAHbYnBqVUPF248xBFPAokkkUwKqaRJ5+XjFxAUEpYhU5ZsOXLlyVegUJFiJUqVKVehUpVqNWrVqddgk8mmWOonU801y/YCATPdM8cy033qBzvsdslFezRqMl+zL7T43GVf+dIVV/2s1U3XXLdXmxcWuOOW29r96nczdOowwCADDbbeEN26Nkfo/xN8hF6/GGm0UcYYZ6wNJhhvoj6/+cMJd+2z39e+940DDjriqM8ccth5O532iVOFAcz2nNbcG9nZdN9V1vCHHdHR6X7oXybEx2gfpryhOQ==
OFFLINE_FONT_butcherman_400_woff2
chmod 0644 "$FONT_ASSET_DIR/butcherman-400.woff2"
base64 -d > "$FONT_ASSET_DIR/creepster-400.woff2" <<'OFFLINE_FONT_creepster_400_woff2'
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
OFFLINE_FONT_creepster_400_woff2
chmod 0644 "$FONT_ASSET_DIR/creepster-400.woff2"
base64 -d > "$FONT_ASSET_DIR/nosifer-400.woff2" <<'OFFLINE_FONT_nosifer_400_woff2'
d09GMgABAAAAADrIAA8AAAAAhZwAADppAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAP0ZGVE0cBmAAgVwIBBEICoHrFIHAOguFIAABNgIkA4o8E4E6BCAFgzwHhVAMBxugbLMi2DgAIEEvIKKSU6b4rxJsOn0LXjPGYY15YO2Cw0OaLDat1lKe7LX/kd9GBjFMcMsf1HuP0NgnucPzbut9BMdCRUWcyFAcIAoqyP84AMdEZYljAk50kzl2pg1Ns6FZOZpa1ra0Ma8rba2ra+it6hqXXTdz6H/OmoHqTFK6e4lXlCaBLl1DtLbmI5SshLIuhPczA6fzYDmpUnFEVyq+biO0OWk5k6/z8vDffv/bd+bMnPsx6Z9GpxK6haaV9ksgNNFMYnVP4qGxiNDF3jtWD7fPD7PVJeuLhP/m9jnGMVhJGvMOnGgRDMmiWN5ucumm4pEorN4alMgf7t/O2ZmkayfpHmnR4Pl7m2m7e19r68xr5hD1VsJVuEo6T4p+9XZF/9/aut1TbK2Mkkl3BoFBJ5091plWChC3xAIT6s4E2AUrwDJ1qhSlnTItl+mTNkUFWKZM32DRYNGkiy1bzibgcWMEtJj011838Xp7QsqgHe73984ebbeeGbUJM1bxBBLgvu6qAACgbPD9jdLSV7XrL5cohXtnO0lv7i29MADmTMwBYOvXflDvqQOv9jixnpFqr+mqQAhAOmY4+/c2UPoN5i4ALfnZe11GiJ2LqOoW60ygPYt2zc5A7GnzhWum0WHTZixDpSW5XW1P27Nda6I90ZlIIroRg4jC4OSplWS1vAxUOizRiGNOO8ck1cMR7YiOTXInDtaftVgX63ydq9k6VSe22m2GvF786v3K4xXtFfUV6ZXFK4OXD19mXsAAsqksHJb2A9WyEix0ThnUfbm/AdQvAPjuudR3LepsBDApQa0VPRjL5L9Uo76gsIiuJCQL1a+BBu1NRRDUHLU8b+gpNHLsUMdWT42CxO9MhUV0Rv96aGtZXQ8Abvplygg/R8A9NDpwFUwZA5sEMPbax8kD2TsBMpAalRAV+DGcgBRqD4pAjhPQ1VxJYQAHXyE9At681wZClddm+1Pz5habyqYwsyVGZLMmgXiVcLJkZiWbWeyULfJ282I/vcGWS/Lqvs+zTn2Wv1lfFtgFbx1vrfaLKCbgr9Q2Yt7baN4vwfvLaT3JIO8kv662J5M4Dvp3QNQwNYaIx40ImfV0AiYvXG+8Q3Ynb9C/kW+3vNK7zPjQ+ShMPbUkEI3KObVkOTkBq91utdmPxkTAJECxk3F8BYuwhAleSX5j0I/5CFL1mdOS+8W+vi0wRziojOCg35RWlm/RbaFt4NjbkKLNSB2FUB7D2D8CBA57zds+Vp8mWsToiN+aMAwPEU0C73Ee+DoUUqT4A4yzaeuPwt3CYJ+Q4OGwf0PRhwg1p2Jfbg5mH/Erakp3naDLIwj77Wo/X9qMlc7M+xUQhmJjlGDsN4V7QIKhho6ZhhhFAXU8Vlm1CFykBkD0RgMEGlIUqbjJMAiXyOTUFNvfmCQ4LxkAsUPHou5xVb9NnDnyQdj7bnO+MQ0GZEBN5QOOe44HNWnXHaIHSqt03uEemsvW1ZrR1bNQ8sxpQZOPr49NGjafCZ9ZtDy+w7mly4MGSq6LTXv6c72zsG4KLVFADcZK7b5vl5YGN+qAYpZZKB3/6KZzxnfXJpeNjJ6fh/iPVRpgFi2P6xy0ePtLWpijy3UGb3i1hX50FkvungG/xc1K60s2e95sUUsvNWhX1Ek0uFEJZP1ii/0JolNsdwdn/TbDiUlDcQnmQNC5JspvJXSIkm/tsI0AQNEB6AEPcaZ2cUCEXtS/LXgweIEIwhxfeC8NQyjlDhz0/UPenGI4eI4WpExOa+BN7vk99Xad5/KkOg4EjHhbvSEdlEhNne/yM+5RcMGA/F1uE1hQcKlEm0CI15Dq6OwtlrZbe46PTCSqzBNIoNKkehoF4k2Xu6N7ksuNw4cPihIajHnfR9aWtb3xYnKCEQm8ze+7QL4mWkIu6PXhH9zbVitSWoeytNCGu1G9Jc9Wfqi0XunJULJ+3Xn+eutko6Zt6G2mkxxfD2Y1FJQC3f51sP2NjEpwKllj7Eob7N+gsdDnLCgLuLwxXNKDbkXUp5luRvq2akyRBFPZnKZMDz29HDWXtQtTx8pegXsSG75O3xhefcHeUEaDea+OlDxDwqzKqFEbYJW9rvXIfsaMca6Ko2A9GF9vnaxkU+2lB2J46nx/qLljzH+IQTUMZYFPMVv8g2eo70n31cQ6Sh/Zx2O1NnRSEPktxr3UCOyFEnFOjKpxWYguvv1bjiKktOvNqtOTcr/pdb/scXOQy1qN3cV8U97OzwGQemOAQvbXQFiW8ZcCL/SJo0Qw6/7K37sjwdFGi2TmzbvAzZEtC2SeitFBA2kNG+i5A0rOWTrYcycxIJ8UXUkwu1lAWRlQbBOg9/FuwG0nTPjQB9TQrdLW2nahoOTGu4CQIXGiLrl3A1YFy0A90J3+qlil8GdUX4JTdm9Xm2z76WW04qOKtAEwPe55gf02++oTMol2b+J5PSMzL7AjpfpRdcDHOBWBgyori2XZC92KMAJDpGNInYlqjQD2L2J/RTwLNrEyVKh9Pu/NUddAll4dTJsT1oonDoaebZVHirBFZpIp3zmMobJILUtAmJVXRHHNcznw9xZ15rQ+ePjwx8tOG2QCD4AtFlnVjWwT6WWM4zdR8wPHimDdAOzzN+sSrRdMp75Td1sW4RopZmFXiW/S0c5Vu203OVxeasvxN/oSw5X9SuG3PfQiBcBg33Wdt8yibv6m0GkMNcEeTi8EutlUi+0qdIxxBT5wpC7dQs+WmTKMg35FOivi+XJNbInQdu8HD8sokubtFcaRK0g6WNwnyzIIBdQVqZyIAUekUwUU2PYC9muSnataKksQX9Vcqo6zlyQ3ABWkAm1AIMNJ9MgsOfMIThuhSXxmrhSEnh3o5TMijxn0jwwcG4gOSItyFJR98Zt2yNKTCSSVT/7vvsZDopufy079obiLcLn3NaTo+pwur/zTIMIrSnca5AVwUCbqsKHGr4u3tOz62t1XenS9BkNw8nGAWPNTUALq7bMQejFQpRVns+HLvRsAC0c+jxdS/3HSHlnX23hUAIp9918lD7jo5n3xXc8wOBEtnLxImPYlyNGQAaCAOHoic6X600BuXaEswJYWm3sRJueIcupu/buNcKt/T5ZmmBd0IvwXiDCwhQ7ONSAoWO23vd4EReJ0SFZ2xt/zeXrvtiZ1QXOs6tl1uNV399xaOykJTUveyWBKRdQoGguBOKmJseWxtErpHHghR8/JAxIptqVt6mwQhP+Y3tXmghGQfn2yUO798kpbWqv0at1pevhWPx3WogcHKdISwjln9I0pE5g4J95W70pegHKtX/trSe3VkhHEgege8lJW2jeGS0+GQlAdzpGzW1Q0RUGSPCUBKCTJ6wP/i2uX2MZoDvu/dU1pJMxK4zv4QPmO3plD1tVTTqNF6u0k3pHmL0H+FwWvCZ4TA1JYD7xNrApXmx6ZcBXnhnpLeF7/YO/62GTNS+/MfLzLM/buzMND7rmeZA+Xes/1kc3a+ETnSlqcg3CNAuwA10HUp0/UwP9VCog34n15zmbKdUg3T4KwBoR8gdB5ZMt5ht4B/suVONsNvslskmiC/tSAJrlLSStxgioWSV5Sb1fJ+1xW1n6JVP0gsTtKBzua8HAV15YA7DRX4kvr/B3hZi8gLCcIJj+Zl679ZB7Ps/XfgDJi4OGtPjLAqRCGDHo6amVlAdrz8AfPTIqaUQ7zM5GQlUboO3VgzuyhjglyzaWZ7pPNA5QKPRUdkePD/aX9mLSR9oDma+EapQt2NrYAfttz0VDzfXJ6fXx2G/3ihvi4nvQWL4tuZsPjyUrjuFaxQXykL/3mubSajIKtO/DLWCzLIERUY8oFXSzemXjLj9JZX4P2o1pFfFZrFPtkZRIeMot15ygLVsLHw4HcQZQUVMqk/n2yb+1zHE5NsXdt44Cb404lr1UGDalpAI7wUMkpG0iYbsiL9AV9PFapwwDTjn5ALwopmsJ0QyqigDQsw9yhry/SFzYNIkce6gIs7NHuvNTcpYh2FP+mOBKI7ARGcHobOkkAN5A4Bykw6dgEdfSQfYn9CAwQEiYWN2+xMCuWF/EUxoydWf6J7z47NTFxYM/CAywXGNTRj7/+nDq9sI43bk+2B0awtBTeahxZJkbLvuri61XthjjnKiA0vmODOVFbsTZJeBnJBTjCmlKapKFN8daqbZOTZHIw9dmoyjNQ/u+4kJgEK5wzqDT6FPcWz42RVdMTDEO19uGzN0cXuNWvWG7sXEkJaLKJQ5lYgXFbZDkQAn7DY4R8HUitZyU9J87ehUisJqMi/tybVCBMptYiJ1YsUFRkS6ajcnNygdv8irShux9oUP4Rbobd6t8Sn5e3I6Qi8+puNfjbX9TMSx9OvTjFjlryl2CDcBreE7slMkdzUvpHiPzRrZCOvPMqIQ5PZch8jvnAftZh1wZ30bzxWCX11xjihE/3VTMJFezJoJ9+DNeEsuKJNzNVakvbaCECQmsRX5ZHG1V1pFvxBMybaSl7XNqpo0pGRyp4cY8fHqppPYuDocH17/0qUjgq0i6D5DKDoCeic3oKLUXhwAlnYkJLrXpgdqOL6nJw9DlzzuzSILVRPtP0P1FncbcRS2AiiWGd5gDeJMrOlEsjfHISxD4swi9avb4xPlxqyfFFyf/8eRYKgUMV+t3PeEkZGe7GSqpX8E8fjJ2EMoqMwJwV22gCAFG+ul9D29dFU+E8pnnPiZRRLfihpPkGRTnz2f1WNh01BEo0V30NzhF9fxcgg3K8FEg9gsDY8nlpVY3DDPazLZ9j0INZP2J+lYNdZJQ/bm1WulzDBhjucMEYE9CJZtoFwRKZYbw2nx1PBmgY+gADtUwDDK6gjVnrIYl0ru4rbm2jTTyQp8DVh8loctg32Iet+4Su10hNeayWiFgusoG79Vx8n7p9++awGCxlD7gn+UB8N2PPDHDRacXdmMS3jZ3w6+g/MCnZQTKb9pZWZsZMpzlk54pOKo4GzYcbJV1GWXi7RpA7FtocpiHQEqwYRd2qHSotgWSZgFUi7alLAXNdwZfXdMb/lo55asL7nrCSM3szH6PU9VDuknROiBGEmptIH2O6mxFdzla80LmM7xzdEfcZBgNqGazjIEPq7imMHx/vIRQ9qYTEqx4V/BUgjQIk6FcJVbP5LqqtQMkEtSJ1WMnoDj7/RZJ++AjG/jFfhLaBInYJFenv4MVNfgT8ctdq5QnCd49PWftp7ZdsvDbZxm3HBkxCrkPMQAibv9u1N3ykZ6omfazm6rnDB7fYfHjlpFWHjzcxU47mcZpRSzhOMggk8YUzkbWLAYWlfWlrMyj3/rxSW35biT+LiGIr3EKXdYBz5mLPb12h67ydQurCZD571EZsl8lw5vg9fkcO6mUAtWO/ev/jDaeFyOYdt1G6KPVh/1FJGrG8NKjXGnWzNyjWcg1JSr2fXb1ii42Ma3LLU09FReKLuqcZ2nvh7sisbZZXlpHansSYG0Hr93YN4dPEYhRDaIJcIuhZIvEtQ0UBO1NmojlcUj9Dn3wRf0donfoahU7MN5S+TFQmlAMCqTC0+D8J0rbXWdjFqC/1cUzIAm4ga/oTsNMD7QsDqyodHtFWgYDc+wfRbju+pa89UNfWHSmzayW9lk2H81b81S0r4tIutJkLkgKGcOo1v5EyuERmyyTLP4u/MvrvlucygbCNDKebjNKcbpchd9hucG6XFpXs5rqE0KysfN0TSSnE5CJAK8YNNnLuzpxFY86sJWIjQMA9Cfkn8cGR5EkyILO36NP9B14tlnzC9T5wg7va3S31kjX55EfGveQ7ZGYFnmBviJcDPDN+1OLqUGujaqTwIAqoBdWqqA/1RLja88RFWNWzzBvJSJ3LUfMW182AhLbt6Nuxv7wYpZqVwdCmUDzTvtPqdXDjfJWw3PCW5R3sIIVSPvUq/wWQj38k6OveKvvGS1vcagj+MWbewGuT6b7zy0mLCXqnhwQdtZfgB4j6XuQbiraUfrhJzYR3eZS7Ctq6k9Bv0qTCGPl6Vn9AOLO1HEPsfo9WkjVhpzj3+j0W/h2nxwkx38fb1vtNiJulq9i9eFgApWw2ht33MvSJv5FsaBsXCONr0KC4l3etXLFD1rZQdwKGCEwDXAz4CoO6B8wzcERqHhQd+8NdQK3qwLFNVMK7SC/cm7tMtGfGP87OcsoHuMRXGO3hHfbKho5e4mQQXCk4O9dwXUTQOy2cy3g8U6kg+LImn8pu/6nHP6LP0HSsOqyUHufo2JXe4K6gUeziVawCkVhFSitTBR9ISue67MgeLlK5JMxClKV+t1Jgc7fB9hsosBi+4JG5OegyCfsrm2MnCtxZP8epJp7P15hk7RhIB6JsgEqyHuJSxLwdBuIo4p1dZA9W5cF2gPMJJc6gqjqfkoViAruxNC3bNFgYXPb+qsgT16mIN2yHW91IVOyNaSSwayE1/FhWfQw1XsC3JLnB3yETw4lNXwMCRgYpd/B4vQfdux0enuLKTrWgjt8R98mkLBcuTfjhWx5w9zJFaJuIx8bp/3yWkYrsh+QwgAF4FZJxeURFSu8epiOVikDI4ZBSFs7C94KnQ/l8oFhWID65CEXnGRoDFpguG6N0vDaMIJGcuyEYBZT/u01Yx3MLAUZKLJbpD4It81tA/WcarBaC3uYdepGuVCSCGjgjUMNkWC2YKYlAqK5QgF7tjpZlttr0c4/CyfuNt2lKT4qjepG9+MDueJjrC0J9zDqC648WKea/b+SQMkf6Hshuf21yH7bLxETnelDLdK5Oj2G8EpOQN04LbZgQJDKIhXV8kal5rH9MQyXLodixDcq1o2xKcZd9zo+9PJic71CMLW2I8Y/qEpmiK+BYkcELgdC0U2QKfh2Njm+pKTOKstkMOc2MaUzDDfMtoy3TnP8I9UO8w4Y8S4VxGriAEmKqwe02/BhIJc2xqG1U1hmSG5e9aF3HqecEJCw71dxdusgXE133u6yNSw9+eMVgfFqe03Ttu6LvixAjvTgjiCelqHmxsJqtDoJssJbORgWnyBu/9b6+yA8+j8oZs5jwRY/8L0527J7IYixxUKk/PgAYvXu+PhGJVkc7bRs5N7IzD218/1D/pjAXm8sK98x10Fv0zDUIzQuIdlPaf170Uvsm99yS3sqUq3bJVYmWPW1JN8qU7wnClEP/ox7h/XBbcjtTlrdblgfIOGqLz77NW8S9McuG/WXFyWtUG1Y1+khKJOsKBpUrBmWvRVapwaUZ4YeFTSHRDRLHvEJlRgQqz14yc3B6jpoezu91+nRqfiLToXVXn8Fcnn3fav4WEdLgKkze9OjmXp+E5NC3xRTFepdJUUv91JXCqsVc50iPjRnt0exsoZ83Fsl79evSYi6d3f7LFHiyZmwGv7PsJubDERH04hybbZDUaFuUiDioo8pT5gL/CDjt1rayMkJ4mlnuGGTQCElndviFhwEKjrha/Uv01/iRXJcZIDUeir6aHrIhZY7DTbnuJt+qWxtaZzGN9wLSZSU32d8xnVQM3u84VJ8Usq1qZGHzqbZTbUisR3P1uO3r8ean4vfXjQrJzy/XSHMjoypHBW7sU62n2v9M8aseR+VEXdGE+/1ANCq5/l4MvDZitmsr4RhR5JZ+QXHso4qCrXH+MbCutLL0UWwxiDcHZ45uuLHJJEhn3VQwgrCQlRjpB5q1geQ98B/14cSKYmDdQgUc4w+29g4Ne2+KqRqNE6gCuV/cq6yOLjo06vdjq9VYnnelAGGOYjIJbzjzjj/7eVxI9g/+Ren9HPmaehJ/pJ+dnbE0PPgi74O77anLi9zhoXRzmkPiMhjuFMsAFsc30NmbQ8BkOcvtGdZjW7Ry7d6th8n48QtMliJXBWZHHsWtKewmkscRtVDHU8I6gRpBEDVLjUwaOhijFp0Wb65E/2edvuv8UggP0SGTDhOAzjLYS9+PXPx8z2WNvKVB1seXW4y5fGvB7LXtpHQLnxdodq+UptVv5qaRc81mHayps4JAO6FJlMtWCFGTpfxJvpSsRtLEIFhCrkpzPXlpx3jQEYdevNxT4bfA+bBnE9c7ey8IugfPC8OHzP+IU1vHsioOpB7xDeZf/HzYoSpUqeDX0mvtYwzqTB/q9Lfh1rh0B1iXiQ21cUVZVkldPbJjDx9obuQU03tdp2iKiIoM+02DV/WO8qvdjpxOmnyyRhi3O2RK6yQo+yMO1rHVyPYANUkaGI8CrCsEb8SAp2NL+eQ7ggTJryFqtg6OhdVCNeyXb/ZziOA7xbZ/gxAuMAwdhi/eeWKsy1apj00ebXFxn2NnrAr6uNfO8W9QwWI+oB6dRmITE2fUsjq8QSVmyKaN0hH2Ll818u5GzZXyfNtx6mGaJrYhw3nrmX7UrvNBJi0X9t8ZDIoP20TSomPMm1LI4jXc5ELHX7woXsyRb4ajR9H9dfG0erdKPBLzErpIMhh/maz00AdsJs9kyjKVGGghsfKDEtroh++vHjNwt66Yoi7U/d69Nslrw3vtl8badoO95lGY9u/BmDV/ZyJmZKNN6w4H0xjUqpcewoOCLq0ynriGe946zadoxTzneT7RJ5VDeh5ZnUNE2wcKbM0ZdsdK40ocTiTYyw/T4acMbeMDAkAv+aKbSk6zauDn7c5Z67YZyyA6wTE5X6+cMMItpOHpeQ7W4SXeNuV2trcjPWw8OORGscijfVCT7EKoS6Z6prh0kqz0eDo8LarfrKMt1FtTa6p5zla7DrzFlySSCYEWRx/GgtBDbPxtAtIkM9SVd0yhR365hzRFbl+XJFa4dJKxtRtZlT+7hIRPTedvyZj88UXJ08LunTMzBQWUrrzrWReUAVHJ9rEB+TQ83Rk3UuxlW358thGzMEH1cf5pM+uOkzb0jmWCQe/dDVF6Y4bRpk4pvil7pUz8wxmyL1VgV4vXgcTW8BrbgFdPrylKxKyDfnxZ8qSwO+1eSM7AK7/IbKan1VMLN6LS0viQi8w+wf64NjYUj7WRY93IvXb5BvVEesELzq0VzII0PvVkmzbeRfe8Z6mkrl7/jMXdpZiPY9b8kVYZS/rdpvvoPkv4KQN8Gb87WWQp7k4el6YYy773QCU+1H9zYP6ZFOl799qBOwaS955vPJelmDsY2bJ+Z3wvBbk/gzzru6nlUtEJXyagen+6qiBGucUHrMkNDcViRAZnvE24Vz/RAY7BOiGSptbcA/6X9Dnp1DewbqESfiOK6H/8mgABvm+xpo+VNWzZVZE3hKN/usr1XJ8xlMHAYBP+nfEzUlz95A1RGYKrMrayfAEH6Lsm/7qk554ejd/pWv23gdysH+SKBGqeJ19C7jcaDhtITQ1zLfQfspPhQhBZEi+ulJhURTHM2MvYj1xc6CVtzu5sSZQQBrxQD7N7FHTvN96OKT3z6c8kY0n4ZIhQkT5y2VfXPXui9sla/3FW6MG8sgL8PRUz7ZNp6uP82Qc6RXZkF7arQYrrO1vvfy8Jjxum/WdUkEQLW/z5dSO/6o1HjauZi3uGBZML/j7V5RppFpLeYSMz6z+ZE3J25b9gt+pVf/IX+iqS7P2WI6qQ+TY9/69nyvoYz8rC/h41nsyxZveHxxPWPjo7WRrwU9l/7N83Y8aBOBi1nXnbxnPU/fKiM3p4q5/B4evIHHz9goH3WefFHZrlI1j4so2Rq4MpiUyo9b71z1Zcg08xqc7ProdCGGQQ+p7CQ/CTDZ6MAqiFAvc9gQtJ4+fOwcsXP0Q2ChXGZlCoZYUg6sWll1e+iggaRx3FPxD42pxApLAjvkRih7OXOn7UKStdrrOAjZCvYm8OisfGQBq9YlSxZa6d1Od/Yehc+iaJPm5cFfIlrPwyp0MlrwuOwfa69MToq+vVbB3cZXCbmOu5N14m8qCfRCHqQ8zfjFYYLwVmRsH5ILCarC7LJ53G21pviRH6+jlXejPAsT+snjI9I7P9wh8cfHvxzm/yiTPNmM9VzfgwNA87YMEWxoapKdkbx6+Fnr6+L6Cdrc7lWOwB9YUGEv3TFn3bl2Iomwq625Vy1028o3ZpPgUrbnFeFBDp6v676IK8EkNHPDY0Vmt/PMGeRTUyPmSpJLqBqT+t1/UHBWxYQb5frtQ5fPBSU+24+F08KWx7Euzy5avYnbwgWU+7e8nfzkd8Vsk0svAO33J7qf4q4xMbJCuwTW72LqnfXBuP8nS5gbX2HajedZCOJQn++WeofGFiPc9piSCI6bSR2Xv/xzwIbu/C1pkIKSwAITJWoNrck/IxYYCyj4p9pkAU/rqjIhom7K77eUdL/lRMDGSVsuHr6Rg6JbooNkkbE0qNRcev50vYq3jiEICo2TPN9PJTflanPtpOWwlUDaqwT4OjtkOWgpm17kUzwk9DozaDlqzBIijOQkfxB6e3GdwIZD/UuJ4qzy4lTacFR3vnfeY6LXgm+RL2i0n3sowljllvc+OlcQ7JeO9Qb/wOYP13TUQ8KyG8urU6IZwVnnCNUHKRxQ5P+MqpJskr5CRsmmVInXX6ehciKzqRJIwQKMU3qq27LMkiIMkOSKcZ0ljPWO7Z6IHeuFNJ+Wq+lCzlj7mgh/+zo1/8ZXDCKgurteMSAvGsM81Glx/Ztz6j/MZI5zoUpIe+F2wLavKdyNx3PYf65L/p1bnUJocXC+sEu8wWUrFl3gJlDeNSbSBTlBN++26S3Oaz8y8gvv8mdkH9nt3Jy1672/XBGlYZJxtRs6R8KAGW8QocRFQs2x8updLjuiEGYBmlOtmsFfUl5vRE5Qhq3X6jpwc5KNJDPggAhh0soXTyNDyd8Hm++U+a91hgISAy4QfQYG9s1GIlYC2nDx1buUHt5rTJLVId7u48RNM32TxgMgqv4UuAbfNNTwhRdh10ZYLDLbhhOz2cc7SLwwoi/+v/VF1KebKDykFtitImdl3HK/QZOcaw+KvaWinzlT0pbygBN4MlbB2chmjYKr5xhGcd9IRM7CQFeFGTCXWKbWJJCzlMQj5GjqPZ8gl4V9dpkjfxM8GPIrErtMuXgm7dFfgBwCCp30kfTiGp1/fDNhCu+Ul1akW+amydtzf8J+d4XNV3A1kn1XyJFea1Ja/HE1mA6z8+kzk47UKpR1V/psZvjLgOchIN9VpKZgQyPtkMz+EE44yb7EiT+T6mm3kh2/ytw4HNLqRG2MlTIxphDcKF1ULS5BP8BElQY3vPU+jrRaxHE/5nHgHFxItmWmjMgH860HH9puL1KRnQDxTieipXEeRG3ui2oqZqQzrCMCmmBtAsT2f1SAbyHLYEbg55htvjH8myGXN7iW5GodvwDBtM93xNRLwwMaJyuY0T0+cX1RC8iSpQn6w2r1UdzTu8xzeyjxPTBqrEEezwhOpEhg0rwD3R1h9vUUdhAzt/vDmRvVNaMUmOo59LuMn5Ucy85Aesrx+Zq5uhKq8QhfMB7HAgffjY/NvqEUuYGdGGOP2BjGuYlcR51VsOoFzxct/vFZIT4kkdRWpxayRbgxnvEXmrguP3AAO1o9JSf8yg2cZf8A/jWf1t4eaqtDRpMsWZ2ovtj5NiY0Awc1Q/k/AP5wx4Z78q6Ssprd4YJYKNqzyi5cyISq5t5Lvo98n/6Bt17vUq+M/9Xd7uwdyl4RBNhsg9ABvO4vi6O3txCGggT+Op6cpHD4uPbnCHa6HrmxApS4pk3urDlzhGucchanbKC+a29NIWM3e+NEwH8+Og0kumpTZqU/OsFOoDr7RVGXSvBWJeKI+nE6oRoarmh+ok/S//53x2j9zvpzosmkB4h6TwKZQjgUDqdNnAOAT0aOFbOMW74R0LBaaMEFPGYkF8wp59vJ6hA0KPatAoDU226z95cvgx65PQ5f/xw76pkan6nbhDI2an3QeD+0tWvSq+UHxwdjL8zCTQtkTa3Gyca39l7i3MoqNNAl0fB2ZrM/jkX9C6y+zgzq7fvZS365BklGyfgFILlrQsqz4Pjhu2ji6UhkSv8JqjZ6xK83J70MgVR/u52b9DlHwK9QiU+4wvYang5ru9dsUO0bRYWM1WXHNuDIxbcbnm1xj5uWR1BNIRfEQ/z5+r1NQwbEOzCH8GNyTSiuTkM9nRHrtUb/U3nA6rQQSwTjDR+Z+hSsuOoN+Vm4O/yUZ5M6ZmRjX8FAmt9eXifMGYwbyxXG/jmpvuZq4lyb3Zzc42vkUuW2y3mB0mDDtv5BWIQxpH/TrkmfVRq+lis7WEf1r1D1mt9xQRNwiC1lcMXd0WaJaAollI9AR1MzRjz05YtjeM96/97mh9tH23FzlVr1C+d21BJmmS/yO8MyDZzsE+396fiktg2lWw0fGyOyR+MWYszA1gLvuim7T7WDW8JAswF3LmlBfvZ8+rnpkVPBeo+Px8ylBoRdKovXV4iRfcprgAl7UFZZTC+JwADZEtgyWsWfVDqF1V6v/Tm5/0/YhKUCwsNPxmElqHVFcEtQoe42aM1CS3MMxosYAtBWiZs10FM9iNyLDPd3ZxCSynRfcxqOR1LnF+hO/DiMMe3zmYrhN91eknQGnT0DxPIxDxcxCpQAZD0AA2wSpsz7aJt7VhxrS1c4r5RpxbOAQhIrKUnxMsYnWRflGH+TIdw/TLc0EJxtUZax3ksLeJGO2CrpaCi++RdGTfBYxHQE/K4/hT8hsxMfIb8ae8i3M/Bnw+vA/J4L8/AqQuVbvnFxm2wuw1WaG+3+7bL1pEgy8RtBqHqxIpIW847cy9j7xS/pP+aAVyliLPfrvGrOPdz9kOhP6niAP8dIwmjjzvpaz+DK0267l0s8CV1v+EX8r7eOlMbF6RV5Efd197cyRt7ClSAfjfj+ClgmmapGih1bT9ydVMotvI9/xywCNbLBFqQa9THfwYVjSugV+HlwS4+Id0fkmIauIiZyAkbXkTprdyAOERguIrB5o82pfTkCMQrNBGZQx+zQggBsRfF3nXNXGRm96EzR7ldT8hB6uFXdHgzPZXbH8Clzj6KsttF7iVbXxpr6TQycttn7dQJWR4TDGgzS7QnoF7NruvGbscDbrNb3YI7oPg7pffccVdWS3i4SAbwww9DWLx5GU3shLiOzRn3iLqBQ06mBw99k2K6c7aKlDDb0KOm58ie4Hiqkj4ysvrERvHA+9XxbXzsvlSlhQ5wZey1IgiCyBqgQ5uhS+/mlG0z6R8TY5rhxMt6dAJvpSt48kswOrkB0J35qCbFq3RzfNqWPu0QJ+j3cdSwfPHm78wurlohj2vVpoVPGepkC98Fet5gdJUM8ueAb7NUJ6nQ6nV0UVKsV2evkOjDqaWAYw/H90Md/+2c4hKqaMGnjtTJroJlWc1SlOtoIaFawSsmXp+JbmSl0HOil+ulKiKcEw34O2StooalOuT3hhvoc/IGMpY79mf5kK3BnRWnUpSrYwHfuUiDs/zx44sVsAxIuCZfAWtMu0i789ewurJ3H2izxlnomQrpg/8He6hb7J1f4xxpwXKhID2Czb7J26dnZXYcpxXw5Ly+4Il7M4gHrp/kdaufTDcV0y1KTf0AARLfKadRZMbNwXYa9o9VfxzUOPCfsoHyj9NZupBkOoMSw3vgOxnuZJTdLpmA0dz5otJnhslWUGRBo/+u49jugHG3L6ZhRbkep+tLHgvNUZ9o9m8Q/Wd6kqeM230OtJi+KyyKGNWAC3B7xbFsTushTLKt1tNRNEMgrdk4bInRjaUhui9NqF/LLDyuql1+LfcJBr8cVhSTojxfQ/6/4AEi9OCvsKJYSuNeEvwM0vntzntAdly56eepvY3tmSiUG14Onj3XXGh+HzxwRn0XVAu5pj5T3tSkA05Z11MbCNT9VfjDo6YzYD0fwNcv4jSbX9NFe55lBsxs2PKq3rAev3gAbaRmLemSXqGuNOu8tH0sAu+1hmRw452JckEnKHM4eMKT+bUO2GOc7U3fau1GNyvDhUqmnBhtjcjrPgUetSV0OwmLRE70bpx6qVcXQwuEOvpg2YsNHh2xUEXW4nWQ6/yQ56AfCJeFcgE9aRP/MRkHvow8baX+WT7scCxXUg7L4cS3HmQrmCeoDrCvxMIfNdpjV6kx0iE5JW09QvHw1yXQ8CNEKyAeFyZ1sVPz3BWOK7RGkLSNYU+TI+QRafK8CilexS2wi4VcXWP+NVRG4cU4dLAYxCkp1+zaNA0wKNhihcNOgD05UuJofoypJUecTakRfQw50KWw1ypfDc/beRGQJpWhItHHLW7rTVUgXsHcbu30p0dKphMpzT+AiTmTXirlCjvnYyB6aTY1S3fKmkBSiVk2UrbkhIR1zBhXAssr6T1yhleXhfUm6JTz5I7Tydcbqvdbs0XcAJLZthqmMyMehyMad7eB9SXKQjMfbjComP/322TK+2LsSv3KZIcTozNndxhA16+znoNXmy3SUye2YA5iDTbhelzsXuw0eecSuKwdXFelgOfGvINZAaHzQt8pzBcr51be0q8fpCbGOFfZ4GSDnRLsIQFdKR3FCmSGe6UjYXeNFQ6Wqzz3X447f++R+cqVE7NDi8WM/w79P5Iw9bZxVbJtiuzE4yn26rob9BKrNNUJqxmkyZJ+AmSQMUHaBKwJEJZ1t18GWu/+NP/Al+aSz0eYymk7wLRiaEZ34KzUhQJUWtVGrksXSpLjzTKiFIqUzRv1BqvpMiMtODsf0IzsjJ3q5f6gRunJSNdKTRSCJQpsnS5SrM2IWqwsdW3rCh6Y1H0xfg4UlDdrN9tneXVdgTPdQhQ/EsJDl/lNyiZt0p7HTrzPO2+fTxA3O0jaDmeZmhTCKULrL572Y30Q4hDM/+2nLkavnq4zQMdoKAE4o9AKQYb7GBFqBZSePOlU7LX+JKbF9ns1PHgt7BasB88Yt5hnMSgucN0U/oTFGYEw3AnAo3yWOdj6lOLRvc9tqks188xCVB6dWQed2h2LXsYJkFJD33A+u+bDAFJxVRZSnSWpHdkKKImwOX7fEslbhnzDyWh50avDjEygl5wNIHG7HQBf3OUzyBBYDyO3+W9OkRaGV+WEpUVVtGfEXm7xjnCRO/zHjGkM0gwz3LUi2O6xRR961Xzm6yRD4HqGH16Oo+/pchj0FZgtMt6l9vqQKn6TjxO4yDb9RRvFWYVbuhUBmzv07UKuvcFb7pCYssUTkWc1mmgPfzLzy6tmpWroiT4fg8A9RkPudSySqWRCfVXsgKa9oV/ThAm9v113sDTkGkleTW0yi9te5JjXHXb9uX+kVVeBR6JYm+Tym2fJPpCzBqTxq/ZxOKJNvaLF/5t0hM3bajtbGm7/4uX/u0TC80vX7RQHgqtngxUuB/9Ws64Zg+f/Dz9Jz6t14ftmvnrQVnVyc9JbnN/VAob3JfSfApX3OT8mE9kaPrvooXxehXmeGxYrNb+RILfj5bGDuwQd5DPfHHcJ8ohvxNIs0JbH9YG74sIMlD4iqAQ0Z3IAxWauW9J/K9Jm00O3XlV8luuU9A5v8bgOdLZHV7hO76wVnWIS11gSly+xQqYEc86sOuH78M7i2d+Cup2FCUZMiv0wcY3WbgFZTlbdlXAgFygiY18/5tJwGIYQxnrMzwfnBDOW+S0fJDVPDYNANi9Xo6AjVOvBObC4n2XdJMuMaIYmBAE8mcRcc3b47+P37NUEQ3iAj33/b6fljuQho3G2af849VgEk4Ubu4oyNz5iZIQ2xLfo/9kRC/3+fxWT4bn4Nx8+iRGGEtOj3Pmv7JulXxvoo15p8FA7sAsa2XKM37kcAS9WVqwln9oLX9cXrRhuqkoNW7tkfRKRQnwvo/ZriVSkkRs6Y9NjrlUU7CFXFlx2srKSzHJBpfFnDj/ff+uXKz5d58/oLNPzpXCH6Dn7rHts3rZX05N/v10BmUQbhR9zinK4O4RAH8Mpx1pCsNKWGpUxVbBaoEUISPcUqdCKG47/3hG+VJWBVjGGv+o0beb5GJXjSJNgVRVee/HYiS/hIXHNv7SzYHsOLH+9gS/73BCX6YzXbnaFJa+hHe+YVstrJKSvZ54yVtSvNwfexnxpX5SvttPl85WKOOQXqrU7F46piyDLxXoeJvAdYbnArc9Vk+AIeldvUqlHKHwU8A+rGPbSlco4iS+srYPbJomhBrSjlStVb1qplm3phLTPk/BzDvojHwCUN/5+khbXarbQ/sU5I6fMp+JK0uOKfbaNO21KbakLKmJFW+x1pE1R7gSIeRuai6A1nT+09/9Z1/Xv92dAPHFgX3IxT9G/rdSMAXbfzj79+WqIEmbBImklJAisCW2Pw0n4f6jhH8AAjVCC1ZZ9xuusw110+bHF4gfk3z0ZYLitMlWkQy1+0DVll6FWZiC0pvieCOFAB2t9N3gaeBLCJEJOPmmnlQPKTJHNZrXAdGxEAh1cgo45UgNWcWPqBcmcTWEn+du431vyaGbWpgwOKjveYVNkCr7vdveGpf+wODL97M8ab7XeXPcnShEzd5fElq5h5vZBFgqJBMaA9ssWSdXkDKOsz5JPzafDxH/sD3qPwHbVvjiMauZLdSzIJhYRTlW2q8As79rTZ3ZZ9PWrtIORaThJzwfeK3vpIN+GP10JoitwopMxcqoDla01VryoIGRIe3IugpW/pWmFiwUN8cslmBbmO04lUS43VSIu30EPBcVR3WUwlEIEjutI08G25x0tCVoTAkmKuiM/7qydH07jXU6wjwG6XOHPoe7REJdC4vxweFcK9XeceILfNnJtGqE0FuJB1VTYcm8sbMI8zkA8JcJpdrYuPj4F7+94a4uLNKo33/97bePCYmRUUVFM2PGBJ3F4tjYxERx/PM3v/WDkCxHV9NZtPPJVIoz5iCzDV09bMne3Sc1itz0xVOZTq/Ah8i99NNTl+lxj1Q1F3Ndm2pSO7/KBrACy0XjMXM8HxXpoknTJsTXDiX61O09dmRPJSkeHKqFrrtC5cESim92SZWNQo+78cWO0e6xiJote83cllHabObOl7HUSF0cVHrUtNR2S4GnwXwtVPYBK3s/uY1BsJpdNa/jRoe2YgFI5ckHkXfEL2UBzRFCGmP1tBVrtobeMsNSw+t/+fCqWwS41Tgh94qr4xgpKj/S1Xk3qUaWbbM98CLJ8efjHmq6ebToVsBFYIhJeevF/mFZukzlCnIdpYF42/KUFWu2jt48w5LyXTfa/Z7i3XRE7es925YQB9pFhfRCjXzsivP/B9b5l8P/iILTQzH3ne4l+ZB/WJGN5Osn5ZP5Ur8cKB5r7mfLxHeK58Obypn306LTm8P8zFN7uzAp0pnrCtQ8FEz+C7SLeZAvpejgbzwpS6p7cgnhE+Do5MD3RFlZehhmYuBecEEdok0hC0jKl0rGpicOaoGHzUek7sMzqcN+PZznDuPgo8j10ZkISloEjIWfp3HmyHX4aLDxDk/cfj0H6bMPdQiwNHCczGs8kds4mZti4B3WM5oVBb38Y4NVXmBwY4kWOXc3qJZVvsDCFf+Hz3ymtrZ8EYqALRs3ipCRlfKLnjZyR88zqrSb/jGbTHkrcXWAzA491H9zownSiB8NeMvxN59l2aYDX2WgVbfLJYJxs9p8QOwALnyHnR83a4W3JyCzw46taM1H391oFjgj8HNJntPOHu6bH5iHzN67QSlT6ebNTbQZbDjWZDBLz0qumKr/tqu90n3KM99qq23Izwd6+ubUKJkp5njA8zCDrPoxgzBMlU2jPT87hyvwcc11S46xqzPfZV/rPGiTyPV2Uz49M2Z4yO5q8yucvZEL2NRjOGh6xD8lUVFa4muvqBCDOWRwsIYFDkwQdIH8Qz/jnv4rVO0JiRVtgXWQXaqepzx0G93XjNtAPjG7weYgsjqX2GM+pszZpKHCcniLf8QZljy2TwT1p+x+FtDO1qzWFT/WF01WIXlzYXeHUk7q5Z4kpDELVrzg3PI71Tmosjxp46Za00QOvSx3SeZDAGAI/08CTufLpO7SVeKhGRkFFRPSNasjridpZjVkAHlvqzODyXcl9svUVqJJVP+5Z5+ubTxlkkRspSwTLkU0TrwJcY3+7828mLuC28409OW2cXSJ82/+iyaFvJlojBgcnhbugKSXBRSlj0HUmBAcR7GtELVhFeoCNHUIiA2FQDsaBoGz0N6DgULwMzS5P4gDjYNYg2J0lfFAdxkPlCR6qEJfMzwOLv7tbw29OITR0Isvt2vo2mVP0w51gqBK6FiGX1QcstWwiuuRNKzi0KjIipR0aEMkKC4ORYgsTdB7hov+YbioVuTGyNm4O3sWmo5E6lhXpCtiROTfK4oUiaIisSO+pj5oq2ndKN0o3ShNVJVlPMqJecOyoa3MG3Y7tJp5w8ZAA7pvdJN0k3WTdZN1k0Fcc1BMsLG+dVN0U3RTdFNQerdCr5fjee0ntDpqNB/FcNFKP3395dOLrx8+g4/iIXCANOqu7d0mXsLRNq5laaTb6cYuCD15cJ01iAaQPi/76+oPsyTMBHUpT33dlv3DmitK5jNmhjmtwQas7fL/P5kjVYLgYBDMDBd2+2w62mLI3J2sQYO1nmI/fWPO1AHzBYxV2WZXqvKq2I0009dcUTKfMTPM2JGxCje75+9rbsl8xsw8Mdj6Z9v3n/InbY5u7ImbFb95n6UjU6vAuDrX9qyxNqbGQp5Xa2k//UCO160b9/X8KkDcONcmWztBPHc7SVXYpxipStrF5j8CpIaXomYEmlpdgYBvSVy+9fx+joV/GJp0q+7gxsmAjjhX+fy9feD4OjuxhlD8YcKfL1jNjkS021eQH/YRAJ1r7wiXQWhRj0DSQtv/fVGvpPVhnfNXqWnHex+KOMPxm6HOuKQmbkqKdVLDU357oCs0RtpWPd2VVaqk9U+iciVxBuMmBy8TsHK71EFGS5Kc3EbYbe3vJnb2a/Kizng/ZWDi69uaJ3P+Wl9zRnfuEJ+HrEoA8udPCvI78bmXplfonhVs87SNc7WanXIF+URZXhSbJVblR8mrle7MxJxtAjJT4XxZn/c5MM3T9XYu1T+ZQhL5ursrchRxHzrcMKbtSgFXcU7O6pv/n1pj1ZlbkLAhRAuLMKGtwY6I4zJi1LerUnK3pBwmiEXqeauW2gt7xwNtw1L76iht3qRMgoHItLr2oQTiGe5baEKsvpeR54C+zCVux+xs7eTzEd2BzvGcq4YD/Obaj66nWl8DgHzh7BVVITikV6H7eD4n1DhfEdRf4+dLsXGY4MUDVaojz+q+CqjxsLhy51Sc1sb0Wjrft6KzHRghIL0X+4Ca2Odip/ETSd/eC8W3RF8iq72yN6XDKMtXwOixjv+Kw7V5ve2EEuswdbTxF4igzteXTGtnKpilYJYLWqOI1n95KxDm2UkAJ0AcZUGLRMWpqJINqlDEI4p8pKRT3RzUYoF1rznkhVhEVIoiUAydTESKkQiJkAiJkAgpkAIpkAIpkAIpkAJDK4CXazAOFgSlD6RiyJ/P1AXAkDozdpwKzR42gJi7RqOY0w30RKpQo3dsgEGU1ECfM7bFXLsByFcldcoE8fGulKtCgWupcliGSkuxcpeqoAmFJggXK15puV1N1dnpkrJdozpuye6IrAx28i6lRcQUhy+GZPFzSXgpqYpAtUX1QPx2YomCws9hiNy+uOgl7Uf8lEbxPXd+h1oEnqNMrUZEo6knEU0uD2VSYvF2QiVqlSlVcmWOPKVlFl0tXUWIZyKVai01pTpPB7haR7YSEY10DS4SlI+mLaupydC5Nu+OWhq9v36jbFxGjJkwZcYclgVLVnCs2bCFZ4fAngNHTpy5IHJFQkZB5cYdjQdPXrzRMfjo+uPIDwubvwCBOLiC8MAQfMFChAojICQSLkKkKNFixIoTL4FYoiTJJKRk5BRSKKVKky5DpizZxrTrcMYmv1plvTWG7TO+6On2VJt+62y22iU/2m6/UQd87zsH5cjVK88NKtdcd8uceTf9Ru2e2+6YovHRBg/d90C+t37XpVCBIiWKae1UqlxZn/vFbLUqNXTeWGGlWnUa1Js2okmjZi3eee+0+GR65FN3yGEf4uOYfl70yYI84qgTTrrsmOOu6DThrHNmF7S1PjTBRYPq6wVMZugU/e+bfKfhcsfjWAcA
OFFLINE_FONT_nosifer_400_woff2
chmod 0644 "$FONT_ASSET_DIR/nosifer-400.woff2"
base64 -d > "$FONT_ASSET_DIR/festive-400.woff2" <<'OFFLINE_FONT_festive_400_woff2'
d09GMgABAAAAAJikABEAAAABN0gAAJhBAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAGoIQG5IOHIRABmAAhAoIZAmcDBEICoSaVIPYbguDUgABNgIkA4ceBCAFhBwHhUgMgT1bZhNRMbZZ0Ku7qn1O4ucLNTrhjoeNAx5jW7tmBnI7UHryu+WK/085TuKoRrV7AB5JhVXFPZp/3cGQEWkJJepgTUOJyKp722F2bRaLJVrWPkY95knTyeK16imj6rn3jZbDdFaXXQmqBJEqkSBI4gtib7hbeFjklz1BdiFe+G/N9dEfL33Jd6Fxt55hEoyhFSFnx905SDxS7hReBcauh6ix6tQ7xM/t7+69bW8VLGCMkSER/WmpVlqiVTrMQIwKrEasmoWofMRCewM0nTU5zeUuyUXuImZtmtSiTZNamgotNcEqihZoEdExfMDkGVM2hymTH0yciTMFZgJRNBZWPXshckyKLbNmkBGGlYhNNNHrF+6NfXVz9G7+/2wCbVEpAS/qwQdNMAtQ8dNeVft6Igr9P4dPzszd1hLtgNFQLOL1eMCoVKHg/ve/ukp928MGySSZaQB39sghcKhCnEuH5b0tqwNKlbZLHwjApnr3BLJkINkhAGOIvuSkxLh1BYCx49i5EPW2p/X4091/gnlIpp5qdrXgEXUZdZWDpzn/f27+fzIN00jlf2/9mQiUt/4TH771B1OYwjQK3kYMaYMHSOpIKO1lJ8cs00mEFDVz6GyjbSovIYWP00NT0pX4n7qSiyphBZ7ywx47QAcOaSlh34b0g9Ktb4t6i1pd9aTD+L22yvpVUqkktZpmpmf3kPoAqdvAIdBeaEjvbXTgIHKQOXZmR05tA+a1q30uUfLjUFc500pfjmZk6Z9tr+8cpKJLe36EMqmp6JL6kBfogPk+p36+Vmp/CLG6kKocHO66q0poZ9uZnYVFwmFhEWDDPYGs5PBjxtLxfHr+6kC2+NBn+gR6yTXphGYw6In9Gr9eaqRIF0ukdlvf1hM1ICSfzv+1WRVXeHtrIYFukjRis5B4i3hBrerR5Hax85gnPuPx/vD353OaPf4kyXaSgVLA0xSQk9GAM5iy3Do7csnrAnt/wVnAG8EVAE97Aj6SHz9X2n1/slegvFKS8ldp5QlXa/dvaTLJESQlSq9ALFydBJTbE75CohT9//3UtH33g9SAXkmvHGWjsiI7fVw08rKVTrd1aZr/73vA//++j+19UEP8T4nkB0cRAY6H/KA2UI4JEKJAUjMeURrK3jVzbCnZ6XUhMDOWQc0cGxwpZyivmizbXsVlspc56VP0k1Q+qZLOpeyiSlFvO/x/fyN9d+aeaYIAEwiaWJMPwcWAEk4wlGhnfdOlFdiJcVglo+rSbiUswm15IQtOUCTRQCX7yQYgEiV/yxDTh5SI+DW+bTHslPwiGxMR9xwyX/dZzmO2dUR8xCIWslgHsfUmpf5dNJdlqRaBBnhgvABLkKSv9n2/W4bTTpgL4kmA1i/3+2mlaHb3Llv+qgEVBaTNMDS993/H0PnftEH3G8u6iCYmqVEhrAPuQP9fJIAQMzmABYBRBESMF/tctdkgHIw4UBy1DDgbRx54iI09z8W3CRWzXVVJMUjnGeRBBi0y6MQMej2hAQuN2WnGSQteWvPTViBoaJG5asBOW3jIEZ50khcMc8Tdyx94CPNYe5lPvdCXIPTqWsyot7CidgZARw5gTKAl9sw/85zCXnEBf8ZTEAA0BjLQke+DowDr8Q9lswALDgCgVALstnnVo19KZgGtc34USJ/kxTgQ7B2aBAQFfAyfoeCSlWjI5hqNoUVxLeSLgVb6vJMZ0FKOahkO5KezOSdYVzGsLz535JPOay5gAOmuh+vdK91zOOEOPVfZ+3UZqBvkKoTBKjOmKw4B/H9zgBew8gNPpp7QAJqshiFq/NjnjW90ij0q/+qd3dilndnxHdzubd36rd7SzV/3Wle/2SvbrGUvfYmLXtgC5z3X2c9yJtObfKoTjIURGEJ/mmqy973uWQ8a6VoXGupo+9vZ5ta1ssVtrn/ZdS6sZsG02qrGK/kD8nXmqE3d5+ITohAC/8JT9R05Z7s7WQBG0PGyxPHAAHk4wL74a7v9igmM4aV/snrvYRhX/LmFefLAYVzh3mW7vWk3zt61Bct1IdreyW1PaMRcrRhoEZDrMxsyGbETEV1FcUFcjxV/bS9VF1WYE8dSuONgxTqsC/W6aWJZSm5pojhJnyiVWQAsHt0CSvsbb1jqCd05J9nZcLxWby4Cc9LBdmtOZDuB5zqiwZk+IG2WFr2Hq+0Al+S6FQhImRQwE7AOZwvbtl4RBfqNbLv9iepplE8qtD6bPwj8Fa7IWTwPltgM5Z3l2SCwrcW0QrMw//3WHNrNUlAcb87osfJcE4afAACYx50szhBp6fVyRXZxsI8SNc5vmsXnfvJr7SYRiA26Oxl7V9c0qW0S0NNRO1EFAFUqB1Out+gmsrIkx50/EZt7VCnUs+hRsuaoTTGpUh9VbiK+24fjJb+7BS3rc9GDzL0kNkmACsKnFpDjL7XkhLUIwNX8+4kTdT9jWv+d35PloDuKnUqyeeC8rGpWA3WEF/toTvwavtW58gOWjTFryGULZWSbnm0aRPxE2B0ILpAgwhZcuMITUvgiEJHQIhaZyZ8FIhO5uIuXeFvonf/GSHQARHga/MK3ckfXEdbOrH+vlUJX0t9KPWMA20FYOSr6ffRtT+eGDAieRRjyq+nUcDtb2/IW1lhZM0ssIv8cs84oeSw45kufeM9hLzhkifmmm2g0P3w27qj9tlpvNUgH8Fe6fyuBioaOgYmNR0CIQhOTkJKRU1DT0jEysXFw8/DxyzVPKciwtwEJ+xbE1mNKvQaVKsFAkozSDxH9Aq0VOP0Ot8cIyvtFHiPuSST9gqqoGn0cYvQTeV6kUFpINPL+TkpfQfRltPV9Ojscrrg08PooXG95fQufHkzQexD2VkTeIO5BJL0A1VbVoFJV9aLm0YzJzIfdLa+nQKvixq7UcTc+WAaj9BlEn0bty+j9ArNvYbmyk+f0Q1zlEconVaDBuDvFfYWkl6M6ULXhYqR9FEhTA4TEHEJ/8II+IxHrSNg/roEF54tMBGMOB4CKDFERPcyryxlzE9w0rLnWSqs8SfLXirD7K4jRYDQGTgW/0qG8G/olPjV7Hbefhutmj7ZQ4/ebAbAegNTjCC6kG3HFLWiVACt5LQ0H3g9MUJjxoKX3GIzxFvlJePOStD9BKMzTEFz+Lt7eVhmTxBSjSIXCvSLfD4me7Gz+M5MDTkhNNR2B90y69UN+GbC+lVFQBEz8+W/XZQ7Qe5yTlQbkbEkAKHsRKHA0ANSsZdRQ9LWqutWZEHi1SdWghDCQB4o+WzVlQzRQBytzmGASwsQ3a4JxEoawkNX3e4tNx2y4bnVRgiFQGgGRte2SwmA4hE2eUZkkD/R4e/KtJOUqPfTci+FkEii1OfvGl7NWJAwPPKMwmuXecPNViceCCSaTM7XCIFQyATlG5FVNRp+aZVuR2qCfujtto+NhR+ndESNGaRvBbh6h3swuCjjYGZOAPaMY6EUw0ko3Z0CWj4F3PWQ3MoyW0gA3pfsoiDsT4BLlM+1L1mL7IQHoXbEAENSvD69i6S8Hqx6gnwokO/Y7H+oHhsjXG0LwxzMA8DOFfA1ymhgx8P7k5MSbRwL1fQIABhJ8xtruIUlcaav0T1SYCPFSzVZLCZNGdqFHPRnEcIyKaX+th3boh3GYh9fh6/Lt67RiNTb+V8p8OBp2hSLCRUqQZo61R3fELoANjPgSLWSh+wznJspXvDEA5VNvKz3Rg6cAlHsu+6P0t+NvM1js+vtJsQVsqtipuFC0K3oUgue5Z/c/u1hYEjy/wH0e1Q2+ZMKkz3qBrzUPV1OkRDF/lcw5fWG/MOEe2aHVmH9aYuxywD1vREsTarsWzeLsFOWsTI12O6hBvSb7HHLJBYd16rJVtyt6XHTZDVddc12VXiNuGnZEn3bb3HXbHf3mqjXdfPMssMhCi+2xxDJLLbfCKiuttsbgvx5ZZ8CgDdY7Za9NNtpsixp1TnrmgVGvPKZQptQ55Sqc5xzxNMjZ+zzPwkWfHWfjwIGUj2rEtpuYrmx23EwkBtWXwmu/7ydF8E/G0o8UeH9Cytv31Pufnhc3GXgNc6TlC9njf5MxqWeya6wlbEhNGRYiwuBqEtBZzGtSECu2Jg30+7J0ZskNuCBCcJmXBi4fHiSZXxegPJHiIPZ0N4vCAwMMjvvbSzY2s9TLy/1LMLgwQ1xZ6KKhlRAmfk/LoAN2mWgGHTTQoz7IjHG+h2rQg//o6PLPckynOZqNqIfeknad/vI9M01aGyc3DRtnRfZ5in1V5Nl47HnMx9/pJi1BCXH2j2mYI71SFpjUDnVyCpD0Wcux3HBQ7WhDyinnjDTzpP7atlXLeG1P2H4eT1qZid3PiZdKtY9KhCoMph8CB4rTmmJgBIo89uexbXYex5KjYd5Y21koam6hriOLYg6VAw9G7Zgo8F73X7kYzej37UMnkvPvFxo5MewU5R0fOhOn6kWtgnjvkQw5cY/uqeY2KGFVgEo225kuSU5AWJ4mkqs5UQ8z7EdPAoRcoeTsxEkFMwHvFsrphuH8A0lRJDPCkbtry4fJqsvJkZvKk5DHMToPNS8dLFPLMVfApEWvjG4ScRumuM0ZWjoZhZYsD40CLbhkSozrYvtlSgYPO2+NWL1r6QgVMjVwyO/M4zXViBbAU/GdHuNaTE7ZvoOZVGeNaVyqsbkYTkRSp4MlOwakU7E0OiYX1eL9V59dM9TrVLSySJauPrHj33/ZZo2NEV2sHhm0g29Wf64gSscuNLIiu8vNDtojiBUBaV8ooximc5d+N+vj7b6V7sQbxwgxNk78MF3ZcMIWjKcaKasnkZtmAp0MCZKqhajur5kBSxnq8KtnnxxGrJNjSaQLh3C8sbYs80unlpxzNDD9+yfKvBwLvhqb19QfaUQGQ1XTdNMIM2sU29VoZtFEjNHEzKptMZu2zezaDnNokn1hSBaaUov3X72gIflsM3pojPDcMHT97B694UjX75vNiSWeAXaCKA+3OKsCCS5wghsMPGCwBwZeMPCBgR8MAmAQBIMQWCEGtGXL4jMDNwoMpEiDxGJTpNM194gEGA/G93lXEsBk4ZwGEjeke69fjAwFLCU2Qa5HDutdKyb3s1iXR/6+QnXSKNUvWMgAT8Lfm8XSbIVDxx4RAS38NQDjAVwqWi9kI2d0GfCbJQe0mIAYJjVFD++hPJpzbU1WIkM8G11HFpApWbmBhj2Sp800fZt+P04TifC7pu89MrlyVXX59F03swiCkaaUdX7g3BfPlfSZWe2l0wloE/t6JqUcGqP7uZWcigee9ixt8dbvO1s3sy/K6xvq+tuSlEgetWEZB1mWjZZCnyfGpvcjYuiFYsZejFI2GqTQ39VUzEfByLQs47hhoifleNxypXR12oClIz2rtZUwJXmxx1NNXo8u+6K5TZ/j/ek8h5amVJkQG09D4jwblnZDcUPFpVTIGgPaxlymqgI8JkG3Xh+08A1ascbcEoJLiviy6rUlb3/AiFQuWOfjOaNU+KnaGXOQOFCY5tSMPJHoIkLQUKmfLr6m78xUPVptckKXKssz1l94arqVGwbqVvseN8Fi2K1sgaVITmtr2hmmqxIzuMWGCc/aLhhrqZPpH46sJoEAHg8WtGhkw0m4gywdcie52IX9aTGpywgMe7Pv2MqGsbVmyGqwjNsHxYoam6/p85AVhpCqkICuY2j8qlA7t049RnP7z07vQB8ZSCnLPI4PwMKFDe8LjCNBg3E6WFKmRijrLKfCjDEKQKdqg4lG2PRRRGCmKc2ZwGkLBC2BAEHTmSvsA0DzhHWEsM2jMxyAEJFEtkY0SVOTNTVFk9TM0NY07EkHAgxNMpnAaxaCbCDA0ZSuOmhFPDgCvoiwoAsyBEJGQLC4Cyzpwq0pMkF+HmVGZcleXTlwVJx77oC3yt9JMFnVjUjdDdbcRFDS0HZR0HVRsgffqWpouxpBTWCbPx2txbRW09pMa2+oA9QJtgsdo9uMHjN6zejTUF9QP3D8GfEvG94+p24W0cDgoRdrrKqruNNS9rrFI/umrjdggK0EbId+DMiYhf/ebFPU4XnUaxrFlkbR2qmZH0DgQwh9CGbOHguKmINR5kZSEgE2YgliO4rDOTy9tshyKJHnrckzIymUqxZTg2bC8pgDaHLj3xXMov5yGnANmtnOJtbOwFKyfaatJstBlarWezJIsgGGORSRKk5czgHkf0Fx0aLODHEKIkK7sJRHLsTreFwdt7SB6+YPpNONpQJ+BO8i03xWeWBu++r6OQJys9CBwggytMj54CTMulsgbO6bPPTG0se5h/tjfDu2inSwzvYImvLycL8z4+es9G+YxHFKgMtLfEm0FpvbUZgf45XgOK4oxyOygIgSEliQdz8xIeEt309QHCvNzzVXC3A8ooxIJQoRT8Rh2+U4RXXhZFRU4izECEqlDPi1BpmMommaopbscLBm8bjkBJ9H5vNzhW7SJUmgLkmnq4zCOsqxJMrjiOw4jq/lhuRKikByRT0NZeEKSlnN4uJVuFypUChvb11E0zJchC9Rarepy2842Y1nSg9tZvFCuNFoYEME2MWGsEDefYDKst7TKxpdYVn0gR4iq5LWWghZ3QOIqtCu9S5Qkjl2rdFW8sKoZfViCsIxMaQhcjCOZpXf7AYwfujjOL7Y/f4QHssx652a9kmNOHLs11VItC02eZqnD3E3wv4Tf9b8Ghggbo45Mj1gaLPCmmygvPa0/QponnbVVSA/ChrdgYcBUQ2fW2/jLmKq2FZBABEHQieLOSUKeRWeJY8wFDOPlNTWYziNCK9rh/WMUYyRCUDLar0hP+B16fWy+VjbbKCMIrONdiqBrkrOdNPs0mEOB7vKnlUZj1+PpSUH30LEA43yBZLYp+kgB0AUY3rMYNTCquZiCCp7VT8CKbuU2DXN39qH6mNh9fYKl5Gcim4VyKQ8g8EXW1EcIktIpOxZEK0cifGAMFYjj5uYgmd78vThcoZSdB+WHMnUD9GMFxKVxdfF2GBF4/Aq5POLfCwcJEp2o3FJVK980HofIm/piuygHwzhDSMWTHKAlqMlEdTmymL8bFld/EAoiFDv7nRWAXR1UDk2kU3teGCYKd7EkqYFpfeEVdW8/BuAvhHvenca1QkjYjgWPrG3hrVaErNJNdMnHmUckZbFU7Xsw4TAdvGhCGdCpISXgutUG1t7LLzcZEuYo9w0R1Z5YhbzQe8+OOOQqmId/kX8Bla8Bhp8Dyb6QVrpztHzT9Essp8lj5Xh5DYDQjIaocdcTdWhlpp8iVfUOXEX0TI6u8FcXOq4m37kMZ9hHZweuchqVpzkrt6CX3Y7Vp7KgioERXp/P4HfVYnqLV4bQL27ft3vCkFYMNyoxTd9AqmDayTnvhcZMgFPJOEitmYvbg0GoYeoMEp4SkkPxWSNzwnLT8HvuPptoGUJQf8JihaJ8JI5no0CqUoffGi16ACmY+VS1mX5RMp5a1gyKPiQNpkjpduGYqfIG0hhIjJ9XQBZ0XIgiH8NUCjbrLbh7YO8qmnOyRonPQtep56s0VUUSMUbFbdIeh5Q2iKCATEjajjDrZWQmI97p3ccCVTqixnQsxiixjgvekquQVCudnW7O5X6ANylql0yulHgMuVRgqR2rcdPOGL+k5hFxDb+W8LHEiIAzembBV32rLlgniW0lUC2yw5c4NJpyQDnwK3F5xrlQwA0g07wLGoMCpBdwN8b367p7QzVYpFdhNKUCJ34JhLBYbJLKa4jnlYBdpko5hzySNGTl9KXfsFvBfiAHfCwbPMgKYOBM0S8qibQGtoM0SJ37RbhbeweCh1XejVbIQpWZMlMHkk3o7J5Ahlnx8TPnbT0KyAmAK6dSxZd4Z4qw6NtNJB0GdGrL6uEo3Jrvl8FohdTMl8yUbg9x1U27eGmVYcpgQwh2En4Sv3aBlfBdg1/vrlwfGjjF02RoqvZpgJ5IIcBsFDJR+KB809uFBvUOdCXd6V3sWk9GRPxyU1goDqETywNBdAMOO/z6k4MnQ4p8zEb87yzgpz6xGtnQvGeIRY0Mj74somFFspDYjynqUIsRM/bIIUJLc/QevdCnOOqil4GNS1kYBSXF1pmD38h4CrgM2j06y6Apgy0xGmUhF3ZilyuaUNYGYZVDaybroR4PaIw0trkw9cwML3TwLeDHGSFseH0Iok2oQBEWe2+Z/ACTB6+XS9uAz+iMEWgshkuuxoQBOE2cciCT8Mll6BzSz63myg1t9dBl+EAzNyEElklXyppg0aF7EyryEniBWOC54abpu3PGTa5wlvpi6RShhjlg0ntdVyvGytfLjknvyMYI/mKwMwNkW2HLaKZJAARP99k1/YBi6gj6gLNRMaZG3Uw3labzSx7iAS7uSg+c0HAUSfMsRbqedWK+nKr8H4/nOPhGXZz3vpkNd47UMl8VDt8CZYnQJkdUcuA1if3fqQck/G3jaDr18U+8paa8csnw3HoYwtQRB2ps6Ebt5C4mYaRtRMS961Oo4VxxHGJguHrGoBQduaLiGXr2CFijKkp/bHkuIv5TKogLNbYzxrDZ41332HJdCkjUwNAnZ9tV+Ys832ErJ9Hx0h5HN9xuDdFcftymgWsCYbkycn/1D8Qfa2G7AAOFRlAn8zOPuQrRkSJtiDIlU9ZE6ny3whZa0P9G32g9IzX98rZExrVh6vDL4ekexDiNasqncVA/uApUrTeDUddZfiZalpnpF06GfoiBPQ1+LkyC6cRtW0vZpNjsjYN8jVELeWLNO7JvFxFDLfcGDcE5RWbKSDZaBQZl2slEURKMGD3gXO6DMs6uPfymWqjWp5MsTCK6yqTpSxvj5/e3XXq+TyUd6MSq3i25jo8Mroj3htHqApbOXtrmEjHHRV4RdQaeguLWE6jhXhQxd6SA5ogcm02xE/j8IsAKGd77q/5DD88Zmi1FY1CdWvAtlgil4KnO2LCVFzOlfxsGvnIxCe/XecPhnMTEX0/Ah5xd4TptAY7gM8/cjJ8xc2LH8VJ022hYeoP58iuzFhhFxvUtxzj6/fTAtRhxtAx6DBg2COE+tVmfwnhgDhz8nbtWCg5FJG8W0XpcAl0GxlL2jKGrKDQQCh5RikLkRJ34s3wawvqOd2DBYmateuY6TQwLr4O1NtGZowtPe0Ibpnr5j44/uM2YsEqZpsrI4fs3R0qbsad+OEsuYTLR4SdDKG0wclCUxFZ0VtCVRfTXXj+djrLI1KTQBVk8DB77QJNMyy/ObA0BfjrxQ/9jaMkmWc4yHkPLjGr0kFS+tPO+GNZphGkDCK9AR99W7k+ykuegVcDQXGGU2W/gZj14EjhVAByPS2avB2gL26flkUhtGdDzFgCBWlxz5/ClZkQbDGhPVC+HECsLpihLVXV56Zs5VIFKXkRFEkI7eaBcmc7X2ovzVyXKbF07PDhHILa6y+4+0D9Q1i2vWK2HzBohSSCOeN4u7GyYLAvnf0iQZxJitITAa4iLgFoNH0e/7ih5jE9Zm/w2UvjH4iNE+c9Llqi6/ui+0iRiVraiiFwJHi/cmu2h8gpC2YBZ913oxn2J8N6nFWX+cBOZ8ExZ/OCKLe8cm1O+JUdYw5+bVDJRS50aNKJRoVDbpcvJNgB/moMSSxwPHgVU6C3KX25s0UH5AbWylPwOajOpdfhmTXpyy/ZFGOZqw4Z9WQQd6yGn9qRpIxtRMYHJhOXrbeEtzRAWHrTGLz4oblp8ExVQUW1PJwqwSAzGWcdK2GpAerVTC9uian8i3E/OaQi6CJM+YO45dmyoAmvw+lqdR96+UWU7virL9ov44sTNpr/q4pymT6I1GQopGfpT8NGVcbDPEy1u93niY5xvlsbxB07cBpgUMZz9LuqrwFKLsKr558I7d0+xcebc8ZpLv7tqPEsDruTkpRzl4a2BL9AUwWQksD7A36dDGQ7JZhUuRtzy1XxuEcUwQu/hxTGecS/JX2HcFdqnQ4MEYpkFu+oqQikC2o108kTWzOd4Z2nY2H9rnvDEQ09NeBxvEBednVr/cVblAj26bdsLjLzqSXlqb+B50HgkYo4xh/Wlx7NAwLT4RBSEPuE6Py22qR7a2AXdg9fAZiDZhe3H+9Gf/m0GwsVyOmjVRfHRo23hvCBpGEWYRLwaI5LPVZ44/41K6RYKOe1iyaHmmUXSV9UbSnQUpi8bIkvvS/p5EGOwdKvhYQ/B9qPZr8dwVIcdXLlouAIlWaSLgLmCvSqPkmReB4vMg8FWyPMSDgc+Nmq63iioAKofqnK400L3Jsyh0eisRlj8LRJaiDhAXUrGG4lTZPH9Nlns0/IS1nfvBRN3DwhNq0aUYZ1avHGUeLMUd1I1i70XsMvvcyTpksqTv1+TszWTtmd8wp0ggZ+AHcdzSCxnU5R0IktXSs3718JUnRPTBUwnJe/CmF6Ysq1NMwCd29NLT1uTXTZ0z3GYodXRow5eTmrim4As3er58Dh6cWcSSKPQ3DzKknOUA/ulxMX4G7hglmA64wrY8Ix7QK0rwIb7yYbyFalVX5mw6ILV8wkfIZI7VHC+V7yfPa4dz/y4YnMKxKRffqWFmdIzyel/cEqlJq11+Jvi1vtcSBDrKBni5h4BBa26LygwawhTXi4+T3sjKNQofh3Hmh63Dl5DCu5Jw3fvSeyb0nJoCc9v6ccKNUx+UlSPdWeV3sfxpRFP3Yc3rJG+tDGJHycLhg8Mnp15cxQvBENffRPd5H57xRGCG4dRfibVodW8FYdJ/cBPhDb+tzzmiv552wqa6vdycyoC/UmaCbDjl3s3zLDMuWhBtqmicuITcn7N3h5hd2XlB2DbCDJzIaYo/8VgJl4F+2QraWnRZe++weMxFG8itD240CjnXg5w4+u1x+1ypMZ/h3zr4BVfBUZuFO+17YeriPDOKbIeo9PVLV5smrTQeVOCyh3Vq89eGFxL8IqZ+AWfjfh5ANyJIlc8V6bkyMKTRnINR/n3m8AQSpjj1ZrBao+H9FmIStszSRrw/d8lmpk4pIODvL73+jW+zdjADO6/lnMncENBzIwdGsxASlt0mzXVsIeJuFmSmp/lGED7+YtBPYrBFiVQa114vs5GlpwySlR5d4sf5d6D7P8F5iyIUFeArVxUWOs2D16VGCeM5CSENperoReZU1aPq+hpJdYB5JtagHdeNmGxpazKETCrQR/haPHPx5bCiY6BSVT0B0neHVCt2dZQPITs0pn5SjfPj6FyoEgDmlC8hl8IV58KxyqJffmZJzshpSJlxLM/OmV9E9h26D2tqOs8EEqLpXEO95zgeLjiY0IfyC+jIn0wqEH9NaxSLb9cMMBKIY+XvbtClsl4nKJ4W8JLLVFuB0iZb7JuFgCOWqhee5n1tfsLeZFpOf143Ug5T9AxcArbhl5SKxHFP32nTIq1oHSdHQdEPlIq92n4vufZJJZ4qoLPvuk7fwcjsqzkVD0NDvag2ot3lZXaturBkePTmK+voOJHyfdkryHh68sAVse+Ips1epuR5PqSNk2KVGNcUfFOA8ceKdWl7fRC0gSDDxnXrTkXxfrjEXsK4RCEwyHJk4qKtJQLuq37dXRVpYPJ2L5qE2aT4xdkLBLJ74708VFdtrybjus7oTBFqg88eKlWnhsmPSrcGHWR14SmGm1MYvt87E3+VmBLZkoLNL4N2/yj+h/oz9lwfGNxqZPqr6VTx0NOeUwfhF3N/XWtJ9Lj3E299DqvWpInBBM4Dyz9ZAwRoXjBfT4Xp+9+A8HdnGSeRTeL70mtqNClZ/mZSc+HHjIETtTs+O73WPk5N4GY9dQuPhFK+VgC1laXZAKvFSALKFIB/tuo4jXuTOeOprFF7L1FVAHwcEvZMJ0JxmLdru/GXqH/4/lF9RdeL6mfLfiT1geeMT6eMX3zNbi997FMvXyzlPFK7HKwz18feuJdyO876O2tRx4DzLhvx1YjeH+UWw3UH+OJ31v1QZGR2O9wYHgLkvnvWJW6mBl797b7f/z7BYFT5Vke7/WeSmIYHNRx9STVemOGr7TtPi9OMxw6JgooUjKHFpGC3Kwrwc+n0EVxo+aarrsTYcXzqGwvYE8YsKTUhkULCov9I7XgUuFfCz5RBi9LCfufqev31YoMeF5jdJnajZN1anImR3Rb4hyqAq2Xjw2o7BZRMY/xGu0Da1kjhPQGDD3lOb8ZBvhKvT3wvPxbKplPGTMtQhwliNpz79lvAOOV4BlrwaOsYPuXMWpV1x1ptUqcnAQz2KymPd+9AEphaBjSd+/HM9AaamVPbGIigcBe4oOgRUHeLGlwV3SiF3WSOHP12EswN5Eo+BzMF36whtv+DzHfE2cz0eK8yKeyUmqLS3F+SSy6IbtbGNK60tCpEtQB7Zo4D1okQRYdkQqrUJpJGK6jrf4VPN/1uHid46TKG0ce5upIaN8StWCM2q4e06au5OCfsvlrp9xBClBc5s3u2pvMWoR/lCtMo0BzKgaT9yWor7cy7c24QVQKEya7NrLuz6MxnpsSDdtr5JrHyaaD/WtrRs7KnjR90W9fBPTXc4YbJsXxP2OWHLUi1y9RHJcCXbdZMx6Rj4hJUzgJMGuxZEgRsmRww6Fx33JcKVb+SC+HblQFL2lvn4fKrmzc5g4SCcfQJ5o23Y25t4YMfiuh47eW0nzM+9djnmS8+Gu5NiJdwV5tEy449VqmySWHVVmoXdneOmJcc9Tzfpv9drI2YD7gdHJOdnof4i414AUPVjV/m4vOpjRKM85qaxK7sja6FT4/Wjl7oJkXRNVMG2zIXOuQZK5zP+EsjfcCfbry/MtG6PfqJVM5FMb6NuyYTURNzGiVcPvolHwVtkGihFNi8TmZsix30Agdr19Dkv1Bi+BCcgtMtvzaftvCRv2IE9qLzcYOz9XKPizUgyLpVB7Qhzp6MDDq+otuiNmF/6H8IrB59bQ1TIvj1ZBdVDB4wNGfQR/UGGlE0bs94wbmbDiEiyKdGWBCrU7fhSja9wOwzViqWcIDlzoKvRK5jsRHWQjlcitMcnRaM4cm2685FH27g8d81CTPeNJKz9sdUR6fwtS4vQ7sV+lzGYkBqaSOp3A1CpTWKL9ys53+mqRjav4hGJRWXI8XoSwqAIFkljoO8TIEf8Ya278Hzi8rH74PRJMvMv1Y+BZUVbXcow/Oe/fwlVcqV71jmhHPsKtrZhRpc76FQ3Pu62kfCXwMEctkHt6z83DOLH4M2yc4NWMsDgpcr6DL9JPjWWqgnmf0kavE89CkqDdXE9ov8p4v2k/mFYZgo9pWnxCfJbEZSN20Uo2wKTamCKKjiTnDPXpvOPmoCm5G5+dYZmBGcNoW7TTbOzcJAiKx9KOFEClTakx94kjHXJzVrmWTEIBOht9eC3F1xKbiWiEGkxzhJLrAfdoovueivcY5Q+ef5DQ6Jqg+EwcptGG3Jg1Rds4wGQnWLPbiyfBzu2trE/O1iaw1h3uzdtJwJRLmhxSsZAM3fVoK1ohFiqOjP20+12UkWQ8SN5mJdw0y7RVBJSCh3kheW2J20rv11RliSiOwouDHHrpk2l7Mbfd/I5DcQ4qq9ep2SxZjXbSLOHv8IUcLxfZbaR7yOCMHbU3flMkY6liegbESbqCNppddiRpLlc5NZFpu89ptFQwjp0k91UC1jsv6NBHvlTAeiG8fZLxHRbuQC7HvLZTk4S8pW+eCpQELX/6bKg6TrCyWoy8g0i61fA9UhuztFsT9YF6cG8BFgB7xg6G9JAZlPB1CogAO+Vl2DCJIs4tIwV2pCbW7wflK8zqczTRjB9JR0E55zqwXd8aO4OJgd5mPFkoe60yFYj0Bjo9NzHoitIKLxFNPNUn02vNrtTwovD+vVeFyANWdQB/ltVGyd0+SqO6e7Rvq2lKRltlvaqzfnracl+irmri1RapdpxScHpjjoJa9voEEX3sur+WxwVK1eq6Lv+GHnWbPsPV1cQUjkX2MHClvGSvpjLgYMvUC8u6j5CPL23eFqUjPLCex6nxjEYYJ8EcmNPl3sGzx9boDUIFMtS+2Lx7kw9XTEvUwBmq4TCByXrZqYr21QWp6zBlTGWwURlicqK6m8Ukp6uE29k9RNYBGJtE9gVINKm9FuHK7b8QdIrxP4T9YdtdgBcGPoViAaGFFI4GybITnXot5r1f4YgLGjPB588273UuXQWRJ2NqJTahiexeQ43HP5y49fXj+0deDV6S5B8IjsTu7uIRUTc05srxYkaUIFNyMT5lpSuCdqWC13CY2PBIPBlqeHuLyENn+i74jcttaw5a6cgmITV2/u5JLVvM+uJBjuWrETAerqLzTvTgucUM09z0dfZ6cGiC6uCShrkHL5tNT2wK87JfRnDNs+B/4tW46Z8JoT9br8moty2wqL81N1kzrO+jaq0abLrjq3adDuu+wve3UfBctZWw5z+0wgelPn9WwFc1gLF0b4m2UNwMRtKD849+7Ibf6cPhJERT0soBhsmyfLXMRmhLhLWX7kZJ2Y5iNGrIllTfsGjRN3sPOuLbVWP5aGUK77DGWxt21zEZPJoNPcYFBUChfgrMTFQVt9m8fA9RGbwgrdKoqcN4gbJWe/y0RJ4kw49d50AN3CismEWlBoL6mt4SessxPtYl/9HccBT1K/AGPYXSLLJFUUXUjmbIZEZYCKuNsgAZBuHDvDpAABsWzKhzbwuHY73kiZeLhrgu62CKUKRIHGIe1otVxaL4JFonV6Bivot14A71vf7jOUvjRjFP64b3TdU6DKwi08edJRwdLHISBZVYXLxFr7y/snNYr/eB6u946TPAwkQ687RnK8avqReYjoSM71Dejdw8vt9s+MqxXRQnZc4ZRS/La2A50QGNAVBIVOAuRG1T21S9qxTObSTVJFfVZ0KYZYx8u08TDeeVpBMG6QrJkWacRos7+Q3pOSflhuVY0mhAKzPDet2qUsexE642GoLqWEQgZBJ/0ObQ6ZlTfvUFVm/in+Eug9toHKuuLtqsMD9GSuwvJOPZFng8tITo7x7OUKX8DsYDGJMghyGvZbGSmVbgGcLxGclu4EAFsB9aXQaOrqwIEn7DvPmZulIx80RYtXdQWT/xezYhdXukNGUhIMl8edTZnMDxeJPpbjI9G8D/ZkKrf+jeSZxvchvcX6dIBf5hym9I5aCExOcl4gVmxYJMJlDDbwjwBsiLHPjpvYQv/NBzeLX6jmMnli1sdOTaFJb2iddHvvRkhvME2HmHpzcFEKyjRaQ/62v0yeKNSGxiXptWTwd268S3K/mkkvAVuOI7YBZM0oHOLhf/ehTXbImzOZNcTBAHc5TbO16u7vMEL/0NoD3JHxq1cuRgYy+URksVQ5I6P0x+Hld4fRedIvUnG0uF32NgLrJ/QZSbQiQYZyrd/+vS7z+ICL9irvjMOBqSAUW+SIjb6ONZ2hT1ecI8sqFEMkD3uLlQg6ANOPf/oiCA3e0IbAsX7Pws2ADuJ5RF7afiOVDz2zZabTdqg+HZ2KFIeYMp4xqqvCzqCk9TajD6653+dyjLMXqZAgQW0T3OatiilN9t7++hkwNSIsl4tX7R5+q7QMptzY/HnX75J0kh/GGYPyoNRQbbiwCf3oURCiKIk0rnD7CFhWAViIHwJmXGhSE5tNkPpty0uHnZ6DLhl2B0KHu2V8dzHYplRDAdiBN76Fw5UrRZUnyhpdZps3BPxHe1s0admvC4IatXQ/kwwJEmLd2BGkO71JKx4ANtWF/MQ3UEj6sGVhZuYZdRx7ZnrVZ+ojldg/9/q8s+RFIFwN8WCLFHiGjkkFKVdzCz04sk4Ic+SZoGM8YLVvWEo7al5eEJOI51OJ7OCcYIPAbHnA5Ac+40tVlbCKKBs4dwDsC0ckRgq+gevBTaYjjpUDjaw2Axc3NQX/G6dlvpgdJEMBHvs0wcS9lWBZWhj67WsgGTx+NpCfP560vZfnTaH1jioZPw4RHrADnsE1cwAemUQI76wY1/AK+pI+zxR/qv7JkAJWC91nJMJ0ayE65DIiWgx0B04aBIhp9eqvCRb0SklqkRCMAQGYddUPcjx+0/QikQ2uUyzdJA6PFMiNHYOeqPCl07oXIFtg23hV5M0m2EHUdXgv68tHVExT1mqbWvBF94ZSuUayV8KXHI8xPX8Y0Y8S46krqXQjXK3ElkPMDtegSKq1e650A2QEh8BCghoPCYiNQokTghROJKj1KVwN9IOH+mQCPHDv0FptfW6P87zxWabCP0zMTpxC5rteniDdsmvql0SSAEW87R46dn7xYmTiHR5Fi3VhPtpEf7aRiqH9SO2IYQkc14HRHosAomP0CLCR1SBjr5VXDmKR+eIVFiHgVbmPkXZvZ3kcJAxuUqRj/ssg/syklhroyIBZOEWTRq3HEbtqhkxwBhxNKNkRRKEz+wt+9dD75kY1D6V+oQcjinm2NLDx/Raag4pDWkXcX0d/PKEP4Uh9nlXWeCqgkz8Zu1aqKwN0+BEeyDO9fDJdtVwWFaZ10cwUpmJ7bZEn38mD2qgb3e9tw7GL4R75Hj25FG/naU2UnrC8Sop4NeduEgUzigXmsM+5ryAW99NpkhfSFPuZx/XPBjfvFfI38ZdYDoxM+opH3oHnVMkTDfkKzhEut63FMQB4bJh/n8pydetFbKqpfGZllR8nPUFv5ARrPBnJTvOErE6TLC4xFAK9wekMmER35QaFe7tNVLfjg8Be4MYlTDsJqnsb+d/QJjMqd7MgeLhfruGoKe8w+rxkq6lCU2Afub++8fOlsNlNe74BRzPlxjUVhluoVSsZ9SL3+nk+w8zZUILlIg6h4BxgZVU/febxGK8rM81X/i5Vu7oAajoSIdUokO/mndqnSJ6r9/7nXW6cJrzx5UpXez8R3b/qk33SL9i/hdM0v1rAxVqtucL5Zr+V+e4QEZN9/PBHfUgJxf2cQ2M0ca/JuTtSqR6AAtfOaFbu7BBBOebXaVe2pW/BrcOUfOPTB5NFpAja6Ey3VC2SUTf0DaISt9KgGzmHvzb7cflcwYCZixsidowau+/Y2FpSv9/dZ4dGqfCS1POJCUnpBgfnOLbqY45c1rHzXWjhRYEq9VsIR38Q3m8J4nKTMdQrR4OaG9Spc7Glxpl0nFHQ0vnBr+FFx1WnXPLon4/YZzKP+TGj6S+EYC2UpHtWfw8t8XEESCR64l2K8MfuBUobO54afd4n+YBtky7l5GOrE0bxMIrnhLMEMrjAp3G7fnzg+X6oU71xwQ8tcf1K/2NuY2uirZIBuufa7bUy+zIvdm1KB6dMTwOo5g9W+40t8u5NXZtd/WrY70hLoK5rq7HujhcB5DeY9xY1sMR8bnUCyjBc9k37WUdeUyQlgLb5asZe7gYLclYTEn7Q5D1RGl5tbHT3mOcrF8dlAqf5VCJ5jwMXUY4P1OUpXFInE7LdtwWi2cOyMezqu0FpcmFePRPM5cquXyhDHqDx84gqMTcZTkLzjb9iGsH3hlETn/O53SJCQ+WBiTBG6duUeYuCqk2fzPfzeKfJgA7oCQ4GfiLs5QsEAw6Gyo9AaW7S3dtauPySU+PXVEqci25hTnv70f7cIWxzL8E+Z90WniJRZp65j3WOesusODxT21GMUO40NjrynaLv/cyeHMkTjOC5Q/jwhzD9kOJmr910q6hpZv5Rj6rClno4j30ytqjU8ILQLgnYJdOaJU9J7eYGd+n7P9/l4OxeO8cjn4HNE2N2+0RRAUCP4VYF6WkItz1liXam+8K9zstnIaZeVeX97Aqz69MsXLaARDs1/w14Zbf/Wp9d+Tvc8UKRm1hXkcmQ0+X1xtN8T12u8eNHb8q42oFahein8nlM6gBAh4n5vFGyUFnz0nUGyiJF816NRXJlSaq39Y+u8W9xUX8JZIJxRtHz7QSUf1K8R702ndsoaKW3i52Oi0utrfWdCbP7MEZAENidKUQ87PYUq/eq8zcknh5gbgbQfrL2BTmaLJjRdZ6PNp4a7Iw1e6cQ4p2WoLd2MjMoZ1Q556ptxbH+hytykqRB1U3cItav1KQTlYJYsLDph3Fs8/5BDznu7+WhA7S/qL2gMHk1h4vNOJk4e0++fO0wFwWb8tGp0671zqnshvD/TaW/u8j8uCXfnvcGNwzG+BdQcWSzVo6Z3yWfddyeGQnlH4+XHdmBXseGRI1hvotn+llijwwrbvsLRu+JOlubbS5s1tXnHx8RyKCkTDg3/51PrvbTtS1EXFtLafRWzeyH4LCmGbPteHlaka46kv/RSbUz9d3GFrhbJOT5tWLPbVQP/Tyd3ynP39TN9q5xbbWrHixR/ZUWmmWhTes1iGQ6zIHQwGz8ERloJpOdGCc2TSyUmxmoh/tVtmyCuioDMGQS5JMiCE/937dPIXbaXH9MdvjiSaQxe9dvfh7YXXiCppRHWIuKtBCqKHfs+6jKAG2aog/Y+T0JZhJZLf35HIc1nxDh+3lFch4XJ+ubMN0+JqG7uDP2MrsPk9GHWbAVCK/VX6CrZSf6INqTAnyROc8hO/hdn7VTPr8zC52gPSHf+DHb/MT5jE0BepTJAJdqmq1K10q/iFoX9yL+oBJiwQVQz8MWC0JKVBE811V9YIUr83Q0/wJjdrTy0RrP4RTsgK7P1/emEeKdLic2GNjxYvl2qDI2owV9Njy3w9pc85bg5LcpkMJmiQMN4xrhQbHlLxfyTJ5R8eaqSLLT/pEPahxEVTnWaoaLvcknSWTiZq/ctdFZYqVawVP3RSQLxM4Y9TvFe7UpS4tqeeBmDgiO8YgIJk9nxBneQ7NkewUkg8fee2RdQ2L6OSB46GrHFxXM4X0eBU+P6V9x7BUVYzWF+c7guEER4CcL7l8o79CjAEeT0vevUAzH46QlYdWGI7EOEr7N/KHd7WysqT2pl+WdjmvPDmEEOhxD/489Oq/sEFHXVqUXI4uAmu9fjgeeyuXlddzrpiz4P+6V0xRB2ZLpjs+EdI3uyOsHmh2vl9P6gj0O8oBxIw2PU1rzM6GOq4JqYVIVb7QbnTcwVfMbbc1q8iwaF4t3fWH7uLCDfafE+3sybIu56zhVa9fF4Ocldnn6ilcpLp5TWz3rjC8/Of4V/uH+qrcYjJDbNjcskzF7jqd5YvURQQusPYA8e+PJ7B1vf+o5Ve8JA280brHASGuQqwDC/tlfDcTOx/DQCEsOZjMv02fhqs0RRPXpxfS5+qk2C+3VF9NIYIHrDXGBrEcQXMED4539QwPB3pAHh70rIYmDDABwo3AIJmm4vsdb1xgyP7buegi/bsfqHwQ0RA7eBx7tHVaRf/Tigjatfb5sKSXLumufsPd51O/Bz6plnwIW3V631GxPcoQcY2J+5WrIP4Uedd3378pfpZbRB57gBLyV/YjbGXIdArhfwsc+U0HWdweduWL/tz58FbPcWzBM3Mtt+ibWeMjXxUCcAfbtmTxbfksBirSSa4qik/rTRnhGUtbu2fJwzInhncTQptjlx6/bKY/kBCogATYITV0XOwQMQRvvuoiqRTLLtTbFCDd2qs/vJXhz9DXKURz4ByFbG2gJaSRYa0Ip0v6zZrFHb6mEb5k/vZg8Up0XbvghllnSdI7vPXFw04fMSBA8QCDrr6WEBvx2iun8X7sREQByBmy8XGxT/dYPKt8s9gsGZE3QkSGDRy2xf3soAO9+uvWZYuv88sEHZ8+U2E4teuePtin2HbjmhrS18mVFAXdfCGNQsmvNrEkDZcFfGHOxfHG6AVKekXRkrTfHvUW6bU6vxSpS1c5/nCU0NhdQjXto1dE7UtlgjOq5X/Dbz95iBbTnJGKsGJwmid1d/WIguRJOnomN4/GNcZpOS6omTkgLzfMG4esDZXTHxzP2mNskk/ZlosvhFaVjHd0N8QJf9O8jb4bj8mfEkhCD1RIKdLdDWrans3tfrC5Z5UXXR2YMDQNSrJPLnFIs2xdFtfqTFU3uoJmw0iquWdd6E9/ifUTVdWrYt+jo28S7lsK0pa+lSuzNva+j82TprPLKovy7dkBBu1qur85rTNSNik8L0dzBHA90+FI5X/VKumQu3Y3KrM83ZL199lU2uxfFpJ25UxzvszaFXGFgE/3TxwnRLs1zKZsMCLi/YtHSM+9aal3hSpUY1qpdpQZCm7CjfYysjnVcLxs8P9lZ//+uEr/FyhXRN72HEeqEWvmjGRtwLVeQlQXaail6lMidyCWmfjzYW394zPv6I3C99Ns4+yPaZTWiYDiogKBhZsVwFxRr2EEszS6P5jcV4ggdCoPsrnvzGjeMm9f8ufeXjJt0SWTmAS/m4+4j66QjC9b6mgs+x54wydZmbei7e2PHNLc/fcpZ0JuARzVL0sj78tVPniOwmeopa22qZw/nTZ8wmxxhnPLVJLqt+1hD0SySWdUhQOHBfhB1MMAABAnb4BFB+SRJSqEyLBlb5rAdRzRqn4pOl2a1Zcr9d/Z3D2Bwoiqej4a2Zdn6jPqnP3vQHw86a1K0vGGlc1gsz+I6bohjmnix7/ulqFNNnuDh4r3CWOujKT+Sv9B01H4TS33HugaOfH5Rz19Ee6NeTsYIg7Lu/V26tGW5s9pWFjX9DEr4jcVZ9vNavoCruKiN+WoFX2aiDM3Sj9kOLv0zKhnTpcfOKYwD9HImXykmqvNWXS/vXNTnrKYCcri2WGZLCgSSVPilaBiRKwQ1S9VX0tljjPnXd492v2MROo7M6vROoPdzNC7065tOmQY4cuGHOZtiSoRsStjjF1zDC59JWx2b/pj8FQhxvyjGyQ0tSBgOMXXoVhMyeyXb9Ds4OyZfFyieDvuv3HT4/nR99KWnTIvisUM5Dhz4SMroXoYn6f7HgvzNIsHK1drUqT738jHyDCwzyWIgLFhWwYY0Dq5jKMOvKxYC0z8no74jb+Zl5lZLg4aL4ZVVWK8owZJM6KYRAbA7GwkAkxK9kRfRr5uVAs3z5Hkcy8xwckdpk6WgNmACaEDUI8da7kyqcbdXirqoiPq1VDDCYjyeVwJsWlsvj7D2+kIacR1u1L554TtOTeSVWeCLPHcLc5g7Uo5GOztAmg5mMJdX9EpJE6Sbj0fA0MdfxfIHIqzOVSp0INlXH0+XN08ahTvDdaaczL3yCrIiKfTK9ZFNWMmiWrnt1lw3TAkDVYKvDpK2Dgqfm5x4WtviT+uwcCEDD0xfX/CC0R56/fPj7z1diOG7mP52Kp8eHjwhx55FZmZ6Y8mw76Fju8jUaTeTBPS8Uv6WPJAil1UqUQxVrfFguvChgAAC/iCoue/Fkk3yIQ5W9+nxJbfVJ1uX3FsClL1+r01/S/TaQKK73hyBJpxKGc4C8LMUqqa6pmRLImrbr3Hx2nY+AUyWQ+0mHKDztyk2XDhhJXvbhDJ1z8/NJujU33l5IeLFflGfWlVAb0XKV1YdkCAe++JFfQkb7Ku8V0y37Q589TxQtttkhwSBkDUq0vzl+gS7OLZNq6vKjQxJ3prtYdGlRUZrc/5p0MZTXAM4HljN3Up4vOXZhzf+qNlEsuoszS3tv7R3aYWuxNyXSNPS1h4H5JmLdfUJVjYtSkaNErN9zqOqobFmI02wRVJpMJ0UvisG+sZiWO4TXT3pF5nho1MweNBbd35bsNf7hj0hqLsCB3b3ybK+JqKu+0OfOSIX1noRlvOrdaWHYR/cSaN5b/tqg1mP5dPixficXphecKIQjNq362yZPBEZjoKIOqjQRG9mrKc2N1RU/TGA4AK87tYTGEzAorocqLyvCHr7VWvTcllxwQ8h9OPvGWhN2zZ69HJDHF2fPuGbb88Xs33ZfQl9U0W//gUPfY00L9kLLchhCw7uKIqt58Z5mTrvtaq0zYE5W3ct0mRClhWVBHlrZt3jBokTV6S52xawXWWVQ3tCL/T9kA/fMJr/H1ChSEEXU+w9AnknI/nTzVUsjtuIxIUR8PhACga3+SUEt+7kzbTqueAFrW3RyXkDvGchmDKIsnD8hkYe43s3kEJyxk6PllHZTR/p9ZGdkdFigkO4jA54CYt2+pIE5CQC8ifFKoO12htj289Ez+lYhbU+dzKTu/5bQX2IyBuGRZTJwpKZOJb9pUnPCpGppzSstkIm4mMWVXqQyPiKibcN1sgeGahpaf/TBEz3G55RGV7P67LJMCfcq0mkiMwzM9hfiYon3JqDCmqGp2u0zWeNrqVr+jEuteyTKZEAB71mrjFmOzm9ZXeXN7q4KPUxpbDZEl7IYYftmWYoIQwAKASgELlG68psb4UxvNRgXLwha4OkrU+A7pr0crZ7rbVqIYXqONJ45L6hZcCi8om8YEgx4HXfeOrvsPJaaeyVUhkylskMfUz86TK0cNqt9Pq5KjfElxuYBk7VS/RRArH+ynyR4OG5TU17Tsz+qrSl32LaXOHI76qhQmS8rqKLUUBxffNdyu/jXiLltu09b/pdY9V6VRmV7SyM2xjypruHrejrEchOo0d9CqlMT1ljlM6SzSKt0fHXV7H/Ku+2S8LxiKJ5PVhRmDSWpA5VJnahUtP6uif3h12wMe/TFXUBhhMEeZnJv5PGEPTR1+olpaZTBf06p++sGpv1ge/03X06544FZBbuvnsmxk5z1Nyp+lpeGtoi7DTEuZLkDE0Au5n0jl6zmEkHs5qiR/nmmlbp114TV/cmOmIVtRUx70LXJ6Gk2iB8EQKyVC71LnDHo145io6OzPQvky4bQUnURT4Zie0stStVr9+28Q1TseRaC2Wb6+d4avE84fukZc87VF8o2zSQhkMmeBkvrc1xO82eCOPwPVkXPAFAGPEos5E+wurvg4SoA7Lth7mAnBXGjAKocgpNXS4pdRsbx8/jrVRvRs19Fac6V2QrHyMXpcvuSB2mdh/jeCuOaI6I4KD6dHXe/Xa5J58YYLj5p3yrudJkniO6Uqai4M21PTNtzosJGTVUU182l6j4C+1jggxO97IzytDvdMq2EARD1xNim/6+llCmlYa/e3et57QWr+tQUodM6sSXfZ3dpXXqrhljlUucsPezvbBgr9ucl8Sxd3ipHcS2dVpRtlvG1Psm1tTxKPS+RXTro0cEd509gyXx21M3+26J+xddfFc+MlvNVvibKiXdBcGlZUrvjbgXeSmXFfC8bEXflmrJVs202Vu3eal6xxYhSXqPh/86wV3zrmaioDW18Tfjcx/7pu9x9Q7Qw76brftNXl1sqY6bZ0j2Nunjq1S6XNmssj7rTGwHbKH7f/LBa9RdG/HlvCY00fDx/hhXu2cZ6busCUfMm+S67aqtKaE5FQhU5vC1v0Eb3Tl8kWdWidMkf1PnOFpbp+Szg8vyc21+IJlAX1nUWVdGeZqRS/6NN1+KktHK5grYreHJQljXOsU/p11Mr8Yn3jK1/jzM+GQbdP18DtDxZwJuSz/Naq+a1NnmTY2BtyKRpzk6VWi1lFV9qVRPxgKa22V4Nh1RLsQxF52gBCiWGSXZASskCN2CfVhTRJXr3VQVY45a97o1CTS1EmeyAbEnSc15oy3rLqYD1DnXAfKS+2za6JAeCOr/0rK2Oa9a+8ZJwsKE+WZE1r2PtBYxsUZv5Dr89awKoAl0rhyN0ZEPHMLxCCLDfCQ2dIjqOpSOxxehmS/C69o6ybqlfV2kofMeqt0pjRbmssTS96rF6L4GnuwfJWTobBYEB8PK2ev0hfOfatXJGUa2eaSxW1gpqh0qnP5mofkfG3xMSzj8lvLs4lhV6/DmJf3LFsrydRafe3OHgHb9BIbQZBJKt53EenVn+HGd5deOa+AqjJYQbLN+ibu8xa4+2S8s/rP8HQa6lu2BMFkPRJlry2eL8k7srMcA/TEXe359MzoVZC2pxXE/s1Ul4n/E66wNd9tQqR7Z+Y+0LvAB3o+j/COFuac6OOQHBucD67v9zYUoITs2+QROMHYnSZds+t88RmV4WnuNY9Wzd49CbvZsrmcKi03h5B3DA4pORMgsqwPg1daTNsAchf6GqzT6ILF359ll5mYKs1vmMTtVKGa6CnBdjcV5riFXk112+v76FvuLTXzpS9b14WGEjFnJLP/tZRy2dpFfeJ5Z8p5RiUr/f5BzZwlD+flmue1psTflu1zawPv3V5J8f4HyNYA0EIrJWFUjyPZSDem52oE2veNgte55DltbPK3/rC0n5pcdmM4Gz1XLd9jkua5KcVYb3HzOFGzG5fR3v9yuJqPHwEIfPXUmLjLAaPCYNQ7aPjPFKb7VL3FNY1L3u3yzGk8KQjmYTP2B/tq6v99qkXyxsMMxPR0t+m7rGok0L+kcy85HQCJU4uUn3D6LdcCT0rqa/lLiY86ZmyxQAEmsPoWGu7a0CAZFOF1KEkNXUtawYnzZ34KCbs3GI5ITndNPWdclOF2xCx9pNXcHK1/FE/xMQBoAgkc+eNi2yNYJr7fzXtXo/woU+50nsQGDm2YG+hUYkouko+aIVbAX+1Ye5dBeXj7fbMstwyw+7gnqIddDQvsdyQcQ5YF8nGXdpqivddwa0v70IpQwW1yTWUCvvkbTKfa2vmNm8ZI8Ffbur69qGXC1ZZIpO2yaBoPVdiS6kW8/fua6DnzEyYCV16XT1E3Hpdf0tenXbn6q8E4gMFsdyUorCn/lySHibeJAF34XAAlesUs/2L48sqJ6pbKnLPX8dbRcupcJFvNgdbjVQai4SD1oawxzY7AcJqmU7ssiXRMt+E5Ks/z2tM6Febl3doUl1DwyV5JIrxHJm80tbQxOARcS3dKKj6mn79XaEEfkKb3Lok21EZ2Ha9zX8E0/5QoDV1NE4vJUSLlJ3kojCLvFX5sJeDYvbXmue1ru7c5k3cregzNzXqVElzsoRRH2+ytTlt9qhNU6GL5dvCCvWbFtmHi659zCePCQVPZy59ySMl3axwfIp48K1zdMFLjx9zl0vFX1PKgTfKlBrj8Jcqi6u0IrdRYXXVOnwpa6J66elsd3G/2RuqKsmbXZ0bHZ63OBph8P5h45WGTCWwp780g8kWy0f1rYdU/mNbrZfqN3HjhZUDJzs2L9n8zvkvfFYFY0uCgUxB0DsFbOzyWzQvuTSi5EuGynRcJhxRqcTllqh5xcVeQQ6iuAFcNHQREctaSVHHrg9YtPE1mkrJpN3GJqpBq4yL5WFNLFAUG/GUhldKEirVfMFkvrS6tq98cct4R+vMgN68ylGoX5o/VbhqYNxaJ+2t1j5pl1kepARHblZC7zk1uVsee2nR91zefK4EUwj+t2G5Sk9upe42KibyzclvObcsk+q2TvXLBLoMJfWZpaXYBwZFQ4HF3gXOnsGT7bDL3cjtxBgYE2gCiwPZiGMuOUsyeSNZ49D8KLQkbS4JuivQuM3X/XZkqrSBHpRVsk3Reo+lymLWRJ63qJKCN8fVUlWFwhzTilf1CunE3LyV+bbn23mKQpXS9JjbWKb/yGT2RjPuZqk1L2U3puw+V0N1SafOox0ULtGMPHdEsEj9A82dzvH5Gl9pKHfWqresX/GMljqE1Ae32mSHYAg7WetlNrhZoOIRLl1Me8tCpa3SGv8dj2muvN+j/cqFIY4uBdwrQpA1F+OAoSNH6EJRS6nf/0WdF8sQm0ew2GNky7rxzQtR7IEHKQzy48ndVX2PXvdkmqgqAFECvOGlS2Y3NKytofeEQSNLsP1BEosLYuEMCkT78gq6YvU1A7WBGS5vfb7Hma6wOqLBsIlX8lIPiZLKObJ0unZeUZcv1FIUK+ia42/I8AlW9OT6+Xi3tVCwk6w8zmPjMOur+3WnOl/8UCLhWq2LB4VtamFlkEk6eASJXqfoP/4NOVfgjV2NsxwRjyKgUtcF0taiTGlzVbRUWs4vU8ECvkS4uEkDdsHQow+1Ff5PTa3jyVfMMHXS1gXZ6pl9htr4I0NJZ7EeDVQwWRx8KJ+ghLmGJkXRbpbUoJqzhd8Ss65o89i9OJ9L0ilIijyvaQsE2uzBTCDv8bq8WkqCsd/wJjXCPtB4p1SqtUpjrOsX1ZEExvUJ1Z0AhiBfvHOJK4W+SmmGq1xSkywNZnWVTnc6m9uj4IKuXz+QyW+Kwc+Uegs5YSgcJ2Qc8KlaroT9eRTM3nOezDr0VvfIvL41Hu1+Do8FbdT0xUvvAaQZ7FAeu2ov1QEkWAIc1J5W7m8Bv9FZYLNVK34i2SzwmcZRFp/DuubDt+lFUrtMWc2lZSduykVvPshsGRxs4cCyhRcWLQ1e81Tetilc9I+Jb7bbEoX8wjoOSUD9FahZzis/I/Rz/LbYzMKYtzTTeLctzLdkYoOjoVeDTDbJxzeS8cw20n0dccNuNZvE2QwoDM5HGAcXgIl3z344FZfInvmwYkXHaO+CW0HrqhNVicKFVcvTnV32o1p83Z1kcBS8a1dGYObCntWzegZqs557eX+qigpEKwb9AvHEyDGSD+PJylyXL1ajd+Te5W7tK2spLpy2OUNds7ffk9p78X4CPgIV7lQgTAYT5dAu59lTDoLaaKyLL3n2y0MUmmQfWM2Qry01/F60KMY9hUJE/tkiayXfqjM4I+XBGa7pMcZQ1Cer2hkRKDKFFKmT8nA2T26Wq52KVUlFfl3ex+sOBoZd4rzK9V+iGKk57FdnX5/NSNqS5QXW8626Wdx71Cle68VqpQFYb5zoKC6odKRP80+SWiO9lKpSGuYyfP3PXv9PJ49lWgeGBwY7IjZj2PD2M7WIFAWjorc/u2Qk5glretq6WupLzOmHn7nHr49LE5B7cFvZMgbIZJF1uy8/ora1r/3LbGaHk3TzIARhJ2fkzXSSpAg6toNgEV493Ub5yvLDJZKalfdNR0Z1ZsWv+kiV5b1QYU2sJOQL+9WVe1SekHWtmGBRsMOOcNlIJkQIpqe4qq1Jvaq+Rqrq0Jbpopm6mLfRGih3R/PDC8PvrpDynMUoz7++Hi9T7fkg79ic57cLxpdgkGVqgnJJZS4RnYyMr0u/DojxSwPbSatQjM3O7fxsJE2JwlO4DoH1uBMsr5Yf3JIHZCIA6873kfzPMiDCys9Hw4/cDO5espufg4jnSnGWrypx/Ouzv/yJLZtlmTx0/wYCiqzNsFZ8Zo2QU0gY7VDba5NU404WgWMzJ8/thYSEuwAaf6xFyZqxjzODO2k0v0rIINZtl/cmUYWFfhZGXHpE5f6koMMIuqLpYDTWuM6EclDC9nnzBm/7lZxXPI7BrCsSz9Qewv3gnVj0sxo97zmM0GxXHh9HWQtyMDK8e6azxGJvcqg+2yW1nUVqC0z1xuIS7fxgcweLBei0wy/5Y+ZgXWyjdPchBsHjcvhtYljZSItZiNTqpg7HXbWexZ7CX/vK5sAAjDZaI3VHF5xqzi8mG5tIOAkSLLB24E6cdfJKgbJOvrb2jkPPnl2sSRdV0cqHKfroD+Fu7bY3VkEm+PK8vWyS38yebzzdGo5ZnaVuZVEqPS2V1Nt4bbacai6vRM5Ry/+8Z1ok69FGPCTCDx3HAAgQWzmcV9e2S+gARb354hV2TKEyi2jd8//OlWaXjDK58BE3081AQBjuekMd25tV3Teb90NWKSE/Ygtva6dwAQ+vv4oTecwcIBEgh4fkrvzqMT6ZIfmtewqfFytf2OElt+y+yrxXtZvLW6L+F3hxzZRdqzlY5rI6M1qHJ+PoKuYsVmv+UkkUuEj4YYwfW40JSleJxG/KTCGrsdAkW/jXiKo2kpZqPC3Whvj4OUpXlDoReCuhfnm23rWkZScfZS4LJWe45tB59jrRJr1qxT1SGsdo+2a5K2nLLZzrqb9zCV/ZWCt9NM7NFuszjrKC4b6GqPabXvmfF0akFWaPPVnmbVDu3ZP5m+Q1Bke9OaFtVN1o81c4hD9yBCWdoUBXQWF+Z2ewuKgjGOwo2vBCUEj1yB90czQKbmysBx/BziKxT+5lqOO8xzwvFGsfvZz3B1dKyIV9KZHEpaSGeORiUrCXYJ/38BkCt8BYi3MFOUL+PZT8RaVs1nyJfqnaUJjW6WxhkzZiMiqriL9XadcZy6A7hDdZ6F1TWA6kJslT2Nn6FGvVw2Uw2xzlxTj3tI4KPuE3vf7AC/5smjHVhJ8kouN3rpjjvKCsstmVKZlcUaIuM2qelPLzJ+W0QgjU1IDQlzoi1WJK2EGJ/W9ufknKsnkqo6Tihlw9aK1UtYt6KkxgBVAPVEmLuNXqbG5pxhYsKAq7lNLwpaZ9kblaiVpZvfJ7uUVUduaIiFADAHIvDG1zm4oQ6dGflNRlUmpPKWINpYTqo0NRAxKdMXnnUzVs+K/9Lt8bkmoVTx2qyHVlxDNYcQIMs3fxd6vX+OZUFnHLP4+I3xBgLI54zgwhdqusS5b3stOhVj7QzEMveLLFbHB0Sa7js377dzbRjP++Tjn+z2boK2ahYh6NqwwqPm8wcurw/SwAwNhPHynYmbuomETwORNji1UqKIeq3O2mXLKjd2BuTXnk0wa5WfDF85KgFNet6F2ajPXM9zcqS4cd0ZlRnaz01uqHCzsNh3tSPcFgVbv5lr6HfrnZII68dnjcYL/D1tCh17GmFiN8CLKtGUIEND1+94OMktKSyUKOenJB9dk7SSDY703fOnQwld881C6XeCkIAa8PNEwDWHd3v/WsJO8r9f01x7IUADKCaLmeKh0ww3h/FxzVsgXo4pnZZYdxfOsO6auGuWiMFsQbmazbjOUxoQ5N+gCenz8FXZgGg+Qj/ynHugCUukMR5woZLNkKDwBn1c8AebdzOM6WJeprrrtANCebauo5rtyuIbDnTDLmz7Lwpyc4b/F4z/F4X55Nbyz+0vV9kJfmNsV9qFaE4fvKlZ1ZCOi5uMfwQwNgFRSebc5wNRgburZR9Mi156XE4V2Px5a+kD1VrcCWb4QFJx8rHU5FAKzOcPIh+o2kfcQYfKi+AT7JXXWOh6K2JqaMMYLPRpYDG+Jl4BTaMaubmpOH12FAJDU89nI3Hx7owBTVp7IvDG5/Zdcapvz5a0dEd1yD2Jgmw20+WyiwAvpXg3su9gBQtlNZvg/HDHzU1xRXvBBTg19QqGx3tBglVPYIZRThnJufKTBS3P/FKdK6lwbfuDCv7CE+kwXD8zo/vsJ6tGsIwVSvbhI+u5LNfSkYmoNAZmAVIuABnzF4sf9PqQv//7LDxCHJ8Z0eCHrsaBGhOD5FfQaHjcd8jpIxo4q7XgRw/77MF8wSyJ1xmUopEY51ozQXAhgeHo/BI/GNRwfVNovkl10K6UpadlWGJ0NkPV/6mZT7rIONopopESkgQOZDnhPH6ISJ1D0hJz87FKdSO6RcGOJiEoJHHpqWqov6Zk/8DyZDhpYJeVhmbZFzL10GgiuPBgAxevez4ckhz/KukqdH4sr7jrn4JDI1jgMGA0DQEg4o98IzHk8PbcM0RkBqqZdK/J3vsFk11S6k5sYetpAAjgyPYGBOuiuHInGpOmPBuBSDREEcGQ5qQG3RJIvgIMnzM4YJLk7QHde5AJPwTh+l42wM3JbZxoVxYyOTS+Fii0e6DMZoNqJTNBME8r8yUjalFjCYfOYYcKt6BY8dqagjcAEnKeBzCRIkWAVuxhd8oRVFUfY2kF/wOb9Ah+p++fFXtKpYJm1UKlbUy8R6kTvXgBkFobyXaRlNiv+lTGfVhtrfgJqHWMzblneBo/HLKi0sgkCC3mkBgEEQBpAvV9iJpZOc9Lyn2s7EK1N4QX5calFd0TqCBifvLW1PDxOjRQNWSShff0vP4ANbca21TJfGl0Conc3QNjQvzKtd/nQcya8CkNfkIQnCQj5/RVEJtIT00GNq0k9k1pCQBuAukJ+ziSvBTQWpsLXDoERelNbfStmrKG3z5aVWTQysIZ17SDktqYw/5oh0lKQjnphuvoo+zEE3suDDwhxIQtG/CYmYq3mHr5S9rZlRnt/CRFDm0tomXzjExXDe+NI0GjR47v/bu7Fl7qlwqMg4HRXPK0yAIKjbfEH4/osEUkhw32QENJXPzrxEXigh72sO3LbOf1lqxUiYBAkC6b5NnYw7+p1DXQtr8rrTv3qArO9oplclOIFZxt6umxEcao+NPZmYcZoEsGtjNMhbFQ8MB8Z7jm/3I/EHNQQu9ODXtECcJOPB0JmBOEYRZFkeKuIoRChHwBFpCBrNFOM8rPufsyHFcQZBwdH/KxlCPPaQHCOQek8tAAiE1G8EB4yvNBvfhQk9m8nBuRwR1DhMcQfSWIhiBAfdWeTk3sfMxOt75AsFL74f5l4EIKMv3/lfTHeECcFLHlG+vnOP1nrG9U4sn8lkiToWM5gAVqK6cnxAax35aWEKO7z+j2XcewEM82Z+y+KwO7biomkeBm7r+AzGCKyrRccKJJMjZZv28MxMx90dzVV8bwVRKuqfZARs/ICeOYY++rklhieO0W47jyX6io6mG4nZy03RKFVlSoR2921eXbw/Vj2+I5NYWelWzc1tixUYFGC/JFnzgyX8GwjD+SbefzrN7oqYE42eTkkXh8LIN9CnvnsB4wOp5M9QZ1+Qaa4oqvA6bSo4uaxirq/H21xfNS84pu63FxraOvOaFG3sOcJ2+bnDNOS1pCuNylmiOfgvsPzmXsRtujuXirRf4StVC2a+q2l1Zf4OfEwxK4xB81wjYxiQMWKrbEzVCY3W2AG1MmTI/09l32sU60Ba9JsGCj0xIeD2qJngSpIlTLWzJHeTwg0vCpSoTMK4Y9dhqXanioqqU3XKKtyHNpWSWyBoP61j22AlrqHm60NM9JMwIMxkg/CaHfwbygbLPcwqJIhIvYAHyS8VDsvauNAU9Bq341YdPlyj98BdXr/PUe9cR1NO2MJFF9cyYirGcozSvLg7c+mxul9myTuND+DI7bE3kpsdfvYirtwGjrZg5RznqZKSUv09jIhoh2VdQf8kuTjezDSR2CycrFK0epEoiqTUKAP7JcBYJlaB28KX5ZjtK/DHziWdi5gPe8ccMW9NjsEBZNZkbjPcuBB2/nTTu+zLhavY7PGjDQ/1h/wPnycDAHzr6dXlksGClHF75YId2YK6J00xRTkZoxS7KULs/4YVYLHuInhP97+HtRZ4oIGAIuDvxComHSOnWSwmM7Ugi6PMkWeoWJ3TUm43a6ojJdeNl0TSNy8BJvThHb82Wn17bnKjIKL2/kHL6MX6LLse62tBc5V7Fv4mOzVFTrmL0HV5JlaWO8CqDqvYKIS0bZ6bx/R4ydyY/m+tu7Bl7AsTKareBTHLLU6o6pC7I5d15bh6QlPQrBY8/HkxGmPV+CTBCVOWhSJz/zjrTlvx1udbCAiExsvP44M7cAJTyCpl1XZpf+ZeWIqxUKYbUMPmJnL8S2ROErMtOjd+jwNCukchRs7JmasW3mYFTGYA2rcsEA4NS01q/vsicpdt1TW/zcNlC8QctgC9Vc9Vg1Cvp4d/4g8+8QmV6tj35XxleW5uKPzGMX+Hyk4DbUwYhjpQeqv9haCoUcsSiYW3sut6vnRbGwy8FKKvFihhJuxZiYLjdRD6lUdnToBvTPWoD0Eg1j8T126QeI0LLCtSy7lHfAALBUhD5YJPjzEzcnkeZzaBsFhlAMpCUJaE5g3DBA1KZItVnJs6/PVxO4qc2K0UNf7g4qjNC9pFWyJ8qRplwTIpQi2l5CbDhz16w42ePAk7R+2wmrPiRKnTHBT/hzoWcPkbeCgKddUbLALObzAorMx1PpjrM1XUarovdYRvxs3z1rOl5+SYduEMAbecwxz/6vUOgeeVQXxDjwd9nZK+TZe8/4i2wdeQEJM0vP57OWz0CI8hug1taiXccOwCOEUVTb+6RKbGMi+rFp5pAySneSTc4vwfyQ+HOqQmtfBdIXmyveZbn80jaU63H+Wwhdxty0kSBOs9Pdpdf/DxBQswun2tIpHOzTv8xjEfh9ZOgwbTsEMTFMCKl5+DwISFdMxyMlLwOs68Q3wUldkmJ8cjnFNAB/NL2o2k1Xg7vJKRmq4CtqBzF3W7v3nOIAp+kXYR6JK557K6gA4mF0T+xGdClnnJLI5u3Dj1/0at/HCngc06f960N/cOOSREIP/zS3f9/6nknREEjPb//nXaglRcctNQNz2xAeN2/jrWDwSUhVL/QVMAoYCsuZgxYMomft3NYX9HRx6Sqm509QbHZk1M58V/9VLiLHRl+OfM9yuGgx3Xzz91Zzz4/44Zvdx+1Cl75g2bIzDU4YHdx0nin6z6GmIOGkq7jBu51T+HwNt2kFFiexV8k5ni7mUk3mzw8O01eIVYViGsiNg1D//RXUOvwymeKn3jjMUynw9id/cENz0AU9xteOJpCSHRjBSXr9vcUjQauXIEaklSz+BUGrbzYtAwdLBr77rQBYgQAyUu0Vvfqq1K2dijsonNf3nHo5qXxGZ07k/zITgptIA5iDP5V12ZY0mSlJCbXTrMvfsHmqtfuAPHAKEqPRuRztd1Hv17razVa5fP8CdLrVbTJXM2tMp73hassfQmD6J4QiZlx7akJIaa883Hdx0S4GdTeRWTDqqb3Qqm6dTjFw2FqjJOrUlo9jibpDCu2iz7bpqck3AffdV75+oLPNFT5LhQeu1NlQ0vBAjwlkSfTWSWJIdLRZljxGU3UwFL/2WMbA5PQAmdKQK+pVPPHO7gIJh61bOH9Iei11ytTpxcuitQqP6GIzC+YWyxt9X/Z9OrrhOhuizB/VEFv0K5YBT2po4wwl0kwsmcQOvZTI1Bq0R5HRu35Qf5n6Ikatw6lDaIl67He9hsZhiohxuQWEWKQSh45MsFopL5Qn7AFdXaVuRjtZ7sHh85yHww9sxmHpFP7/87b5o8xEZuvXYjGAiyVWxiZGfPfbroJIdAuKfWHTIDlDJA9NMB9qMcVFOTAyFYYxbRV7t7Ki71nZxaViy1yynPh9+uGhVAWLibmUOX/vejOZ+9aIQi7/maK9p06IdArDNzkHQpCYDEnj6WyOlVSVPOCghDhH/+4yfBlN6bNEfnKw1WXJSD6IT+llRQX56Y2QmicDOd47uy96VllMsj5V/aNWUXdoET+1gMVp1LeOdaYlNm4O4le3nF50KGG+EewzckPhdHnuDLcui0N4wkVbP5RlJg+Xc99wuJLfxBE/OO89om9hrgtJi65ebyLNo8IC/XTQrXPyrKONIowCKBRdIjYTizaNn4FteqdhTOTsA88qq20h1PNKq9TNaFcNP89gIYZkbuyJlqz3qRY8grUt2brjTPDMZrasl3DH3vfPH4p6hJxRJLH/o0GdsK5Lviol2xgVwLTmx1iW5w2rx1m11vxBC7A15+5eEynT2yz+R3pHvtkY37V5xE4ILXQxHOsHtZFw5hABydKGYFzxzGot2E766c5nSMG++TvVBWGGVCBDpraFl8lt8BAabNEBCt5c+8Qvq8LI6v/uLoT1oARJG5LT3lC5tYkAVN3fPP2GaiUBAEvcdA9p2zPSGslAvM0xXa86/lnWSsjs2N99keLiv0StX5rLSU9lRUrGsL5OJnLvqbI6Xt5rg36wpUj2SbIyOqPF/b2fyoQTUns+RuhWG9kqp95aq/UDSfj/UuPnhSnbUiMkYKYY1gagSS+FKtbF6E5FYLHv8OF+vF9HX5ivfkioVOS6+sNbcw7TLbY+/vSfHHK/QzrMHKuhlgu+i+eSXJ5CpKfEtXntJFcveLOCMyFGCOZi6jMqFKRPrLC2fqrfSSH1y/ibT6soKI5NVJWy0R3RA/0lTUL5VypZpkSbzVUbhw/+3BexdjfVag7sjzJWoex4JxqnLjsjmsDs9MNLxLbuFoNlyoEk2LHW+hXLI6kRa6EP7i5w7ROY6UMJfgon4ugH+xRLJceO3r69r4ibjzRaekhd1vjrLE7/cdvfNWxivVTfcwpNi+3Xfy5OipBxJzG8EvJQVlt4yOPGoUB98IP8fv0phmgllgGsxIv4x/3+MB1jIt7zzuXMfcacnhSmlOOrAf9VVens57cSk4F1gCLGNYWR/rDmbHlLWLbdusO/b9NDChlFrTRndaH4YB4qEAxkJf3sJlqUEEZOulvA8xDF0/5/ozu+oat5e66xW56NwKFU7d7uPuzBwImY8jaxXCvyXCalp51Vt2jT+N4lwtwUaRrt81+QbmVscFD8qG7p0ijkA4Cx45b+KOliTKXYrr98fwzQUAyMVMk18ldKfvqgzg/YfxAAA5/PEHyVmo4Lxt2R+29cW5WH2MvNP3b7cXPnCtbVsSVb8UAkHfh7cEtN8JeAmPD+ANprIv51zTfPO5JaYnHE6ThjI4brRfa2WG93z1+3TRwfytuRNk5S73MHMqp/qGUZjJWQhjOf0lzG5mCmTSyrnn+l+q7k2K3Ren8Tvv07KrqycjWo3cwZudL1w49e0+FY3OKXztvVUXeEBGre7r7Ow7fEluXCfnwdfi01zJ5dfIXoEMmEsldJhOcm6DjiosOWBmefq0gyt0jZxnMjZGewAIAUQdfwy3cwPFYqowN45vU+2gUhLfyjtt4zaDMRXK1O3rjWM63cf5ueTZwK/uDibEhN453LHsH5PzmRWfFEafqVXUzx+jVWHbs0fE7PK91B55GrZ92v0LH1u1e2dVAwAiYODdflp8tH3t49SuTjjgbEBuDvBpCNaH3kfR79UAWJHi+2xNaIS1jSVkG+FUr2dXdx6CwgjLtviBFWnSduNsb0+4ptwdDqujnz+iOyI3ifrVw6q2fchlwtxEVGtdXsuKCG2A8cx95VYZsfAeOKr9/MKwQLjLUHthWp00UyXzSc0litN31I2gXzQ9fVEomZWFpqBYacioeLFZXyq9L9T16O0V9Y/3wEzdslLD0b5nmUK5APJi2JdU5u+vn74mg0zwz4IkfaC7nI/hDmMY7fpJX6GtOCLcdV+zULgff04/bE88zlzof6H2g+4A+Jh++WsdXdxSrWBw0fOWqLPs/9etQKhx+Mi2z25D5ujPV3RCHpEKSXYuv+k+NIIzcYJEeTa0lBs5bBiDkaYF8yEIwdZNCLkQqtaNkeVgRqOWZGNHLel0qKuiodW3aqW1VKbo+e+VJ8yh/vfP0RiMo+YQvEiPGIPUGoA8Jmn44BG6mEICj+6j8xDTbIo80LiJz/NKVAl3vLKowV3+9kWzub1Lj2/WPjzbfaSH/zRTGGpmrfaFYfhe1v6ukvL8klKm42pUKIOmwl8ulJAxJuP+54+bN7Xct0dNcW6no8xB6tkZKs7/5KrQd7+E+qFNja9dKA+JVbedUhWEflvTPfXSShuvafvr7UqBSDMx+jYLoECsfoeFUL66RuuHD5k8r4D+rz5bupVUELzw82/axI3l2+0BNh+moG2ZaKf1ahxlBUFB77iwPJ1tCaFuOHKvSfts/pOHOZrKlRHdg8xdXPbcv9yNFUKNcpRCzVWJv1X4z0YMI2gYl9p7GSDrnWL3EUhULir0UKG3T7gfmWjyQ6y/+63jQoQ3Veu/8Z5EFnydqzBmRUndJSFn3zcJtXyRZL6I/EJNXbI9n6nKQYgJ6uMwu24V8yNVc5GIbQ79v5JnwDu3P99Ly1/S5aTLCtU/cce9C85am+h7HnwoENdpyI9xIfk7H/MggRs1axX/os9SWY8OW373/HHCqkryIzZ3lz4otV4VTIXmH5nx3YJGsXzjy4kNrtW9Wwz+M9JqS4Nz/p6vx1h3SnPl0jzpoZbnrpAl/y0WHkISPn+D72MzW2fgbJUxIDjB7IVZO7jid8uwqE9wrGTPpYmejr3faaxTv0rgRTx1A8AoijKNObYAhJITBy/AgcUdpB3yuP5lg+xWSk48vAFnwWfAP+BGkftMsFw5UWkJ8V6GFMbv88tJRYsYF+znRb7vSxO5DJyB2ypLcfYxmks872zyv0QSkvxPkmLD2BAv/Pqcb06qtSDDfgYz1NlGdswkoyUh7swjwplHhCNHhHtrL5HEEZeSEOLFJOX5q4wfur/kqllFfCG8I3EmZiQhJqYkBbOvi3/N74usQsWRuAhXEYldeCR2BpEYTXbO3qoshJSDc6k9xidsuKBPb6XI8VIusea/oz6lODaU2v5M2pQx8rhysOZSfLLF4UOyW4kY87i4SM9TIpCdx/vmm4bwoFX25CM0uNHlKV5kq4YQ2FB5+yM7LXZ5Slos1xApiuybXfzXT+O9LXOy4e50tOm3Hq9tV9g6u+KPS9PmsFHpUIvlmzmPhW8Bh5TBredOh3JmyuP/icCnpOmvDa/1kh9t6O07gHLXBle8+f1NDKb3W9+HO3z+jc8KbSfsw3Zg3Uo02HJI3duBzbg3YNYn7BCYOvjJyheF3tTjE4y1DXF/PoaECExdxyeo/cTPvAQK7r4/Aamn7HQYdr8Njjy60a9ywxrp3Ai4lfAXvkTB3ZwoPguRumKz2STOpcOU6JEsDiuYT7u7ndjG6Vi0p0S0xHPKsTcnTE0nqFm245QtjJXw23Q2yPETer3LqULQ7Qo6+jrDbOJeCbqn9uxgItdw9njs+UB0tij0T/cPr+rQAABW4F9hQToFKz4RiYRHIJcqwPAdr/vGF7MwQqxnf6E5tUY/EAg9AgINBGsDONcGH/0JxKxJNevr3O3/wsi0y4GrkllxGJgb9j5VAnTAhzg0RdvT6hjktgRX5W2ZMbZBk3tRA9YRevCT7VKxVYt2amePveyyAWK9nXg86PGgFKARI/Vas6dqrmprlrv3hGrCCsNcgD7yHTzpmPo0xYd5iAmwOI4bqa0K3mcvfDh3BGLnYLm0OiZV1vVIqSz2A3Q584gt+NveJfTaw5fny3mPK7JJxMxFgue9u8j2ji+GFcktpCrswFAwhc2wB/JlPqBJbkKGz/YPo8qI/9q7uUEdoUurOHRsrCQPt8D1YHvHvqQE690iWiMI7GNYV83HHaEVtrKpHJpNJ5PI1MUEd3nARLtKhXJOsU4VIBP3qfDw8WKdrY0A3XRs73X3XFvXFhEuhdGMVEov7/BpEy8EFJxk1bYxk+QEiiIII+JmD1mWuYserqMArMitehxArosv0MhtddCgYSUQTt68upqOkzGbofs9mrqcsRu5OBdkACh/IoeQdlHGKdUsizRDUpCnuDCZ4KFSaik7NMS+NkGevsFafwJICbL1uaGgaQlwoHDA7Ix0//0oMgPmWY0vlLFkBvbnYBiT8ZJ8TSt1Lc4YR0bXVGeMmlbCPNt955lZt924ODxYzrGW2S7bIgt9ahIlOnjVR3pSPDi9IEofzNbpUyxtQMI8I0K9MOwV5YfC+sp1h+0mVoPFamT7xj7gtTjagIXUBQCvjrB9KCADic0pVFJJg9w5A6MEOqemtq2MkDyj3YlNCS24CVgISaBrZIGFKzB0eG1Jg5ta5gPS/S6P2s5bMJfZGWJd0533M4Y0X7FaARw61sAiu9u0TZ4GHjOVT9sLHKiatSoIJMQj+z3MGFFtE9QRMJspJ3cHLHrYCbTCPHc06BXynlOR/XaTQcYxY50Rs0PsaSJEvdktV6EvZbgSzninGyRuOeSCVjE66FeBbCyCDOTEfUs7GV6ejlOJOETPemcimQ9wWfYUyB3oixj6Lzxk77zTceOG01Hp5ZZNnO9gQWn7t2GHE89qUwISTsZ4zNTa7iySJbIHQduNLZ8VsP+rlnPR589xmcdctDcRuuP2+VRXRea7uiangCG/ZK/M0WgRXo6bMte+OHH9ymX7qswEAy7IWue+jyY1sA4Th/IQsb6MhicblX5DjDlZu7rTmFK62Vi39yPBW4CmHTleqxz30iIKqKEUOOXFWetSAJibiWrSnyuOPVLzegiyi3Pv20FWMMvgpHfPtYnSkWtJUb5scyblNLGF0AYZcy3ATsKU61X10DfaRSfP+kAMpS0+YtmyQfnURCxaFaFf19drcNQmmTthTokJlWt8x6CYgQXkGcr/TtiefFFvdCIEhYx2FZ3Ls7fvr2cTrOYObZNE1Bg5aLxSVpuoBaeRV+2gMNV7oYB5kA9UDNVCokIskCyhD+Zn0EIwRkBWET9QGDBwjk+dS3wHVbBLzktothjjg1ZeP7dZTScai93emto548tJVukENhHcXAOAzIH0J1qiPo855mee/8RsFVR9iXml2aCCik2eH65nMwJAf89C+tR1YSFut8SyuCxSOsLkrkIxWwaEO60ahQMyeMiiqlEkUDTqsDQ4X0Musbdh2tDyMtVdL4H2ebS16srcWphNenyzXmQLprXq9N7iqg0tIufIE2SIanrPCNPW159EbOW+umgCFkCDzBX/vlmDKuHgTDpZl+hxr3MpOG3v+HGSp/GVNq2nmkTqMbVEvATfUikW8+Lc4WEhOEa37eosbz1+3z1Xl4cHldJu09ZZYjONzA3et7kep80mFeREF6B8JwIZ4oCzKBfViM3c2xWTm4ECJ5BxsdblFj9T2XUL9x5k85tVnlJDqryD455zwsvQPnd/0UIUy1NpgO5hC+RAGCqCdA2OPunN6SR6yJM/0FtWxoQQGRE7udCWlRtSboLpgKaxxOd8BuVZD8yzKJ+fwG7Wg/05KK6HEdwHjlXXNcA6i6MI4HA43sYB4uX9CM2LHBCXq3U9/hjhrTcf7364cjzsdrCW3S0bzyF4bnDGW7f610vo/9cSJtTl/x/fXO0HlMCd/0CORKTu1yRxpiTe6jcowL4x+wtZ2CU8AkpnBVMaS50JcsvSfQ18iy3HjJb3NqW+hwzVbDuk7SFqN9pjv0t1uTTo9JVNUHbRUK3VCazJEOd9p0s6Hut6TND5sz8VT8c5Hc/6C+PM5x7j6Q/2aMexo2+/evb0/r1bw6dOHDmwddPA9WPX9y9pa62aP9g/q7ciHQ17nA6bXZJII/p0GENiRQIYCzYdH0PdUYu1yaoyzVzswV6uUwInlV9G8av6lks9j66OkWGiVDSHzx+EayKG7rSdTfhOrXJ1bOs0diwVl4k8qmyo/7yic1n01LMXeiQEx18rG1AOjFRG8Ox3Tm6Wws14mtYQLA9QrdSQZ9knYDc1LZ/6frECshJ5fN0sqxh13qDnkYc/fH9eT2Nd9Q+PbLwj//x0LUzHvS7pLNusisyxaPwPXXAx99GOThlLM6cKnRYY8BN3oiS8K2Fff60dY6QvSCt8xtgUIQSqw4yA9Fw4rUIgJAYh+/02n0uHu7tl36kv7GHr1dzFJqO34mrGVESGlBd51YTgO7dv2rhm1dLFfT11SxfMHx6c3dvcWBpz2Ky9MPiR+08/7q8tYO6OmdGZUSr5Gy+teZEP9QQJntX0ERno6iwGXhvEIhcoQzYN0p9ksYQzE9FamRHDR9MBQ1PS8LGKmMuKjiopBi8/X1p8dXl2slmNBu1mpZQ7RQPP1QgEPWjTr36oxOqF/9u1NTg7nrC/e5v0LYWX9tPhBTSjl5reNpFqhqqlEE9L2GKHljSiX4xkQV4W7RXAGdpXP2E6709vr+Jsi2FIrKaEfnrqZMhvlz8b8a24RQtS249c3/0s4clEJBi8ok5oTsNd9Vpk/+EhQF+7emrk6ZETx3ZsX7Zk0cLe7qaGOYtGh+fN6Wyvrsz1OXBGoxIe8Xdug3fRsRtKinXnSvXNh909Mc0a5j7YrZDgUHgBhFkDNgjDorOM9mhhBlNt2ph+P0u/eSZWii3RJGwjC9OQTI/Uj6jwtOAiuMTmB+9fv27p4p7uzva6pekncM7s7o7mp1uerquOxxxOJw+V2MKLxSIg0JO7peLCESv33B1zOktbFl7rxUQ2Cb0IrvCV7ugWrb5SRWpF6tquZqy++hWb5ZUHb74+P91fD3pcG6vZXVXEvly8wZs+kWW2PYB0hCqGTKEaZUWsWGLpTQFmaGOCJely1rDgp9Lmt1+trrz/3ttvvTzfrGaTgD9jeVFixZbH3n4fKYuhff69+KLC5E8Qdb4hp+OxVIdEaNA5eFsUv9i8m7Yt+R0SpcRSnAKugMuEwqqeFiGHnWLwWPB32IyLyVu5D825+DUstGiA+lj6Gpa6wYgyUrhZ1XTXoXXtTc8vJ+b8Ri9QRxebkWve8foIm2iYJRSTW3dMrH7Ek4SKXPrHO3Fw/64dGwZXLl8wr7lx7iPO8p67br4+3J+O+Q5W84euyVPf1VX0N0eE+N62AEZoFsYYbnjnNj5qmpsLRd5IyzGQxZ40XLFSVK6XRBBaPs/mTUzojMqu+m6MnxdJmZ/NM4aVHzr9XXfccj2f9vigryjKNKZYspWx1/5LiweEWHz1VUR2N4CRUbGiAiWQNki+oBU0cmkeckSROJWPWuQ/iUCGFfPq9aZLrN5iGV6JWVbdjU+cdxLaPVNYd2e2n329YXDFst7ulqa5s++58/RYWAx6AeMBl0vZ9o+99HlJtgaEKm5FDsxVTG0uIKKOXAA/IUeHxLRRs4OFIBzaxEYYR4rlcXyPuqwGwpYFlxMyPiZ0W3/t9Zo5d91xfePkaLng2rXK6dBUgaerotGCfZFIInfA25gctB8I11A/MEgrda7g2tXycb/qyMEcU5cyPOMdl453r51U4DWoO79hlPcF6PVzYlSxACbsAYeFmy5oKNifAwDNmFfsWdCDq2Bf+BGzOcDr9p0Iy0cffvCBe+5aPiXUD4Pi0etmtu0/eIE//6E+JrTNvpUkCEEi/vF8HZ3Itqk3JQ1WP08BnhtWMWgFVEoJ2KEbFsUyls75KS2BAl1pRixsOYypFjeILU/QnFVDfaxOlA28PZrBYMgH0UsA94rrUS60eZd7YJ5D4S2YsBZtsur7GuOc/ZvNkyKNrhKw3N45w57d+/bs2LJ6xaLTe05v6a6cqNU3MZtMZqnJQrt0UINWU8ULd2SfiQr+gszCecFOzcaZ5iWHS6FzgTbTSz8Pz6GGYncKmsMqqN7eDZQYkUZxctu6vN6kBJ4ReVYC6SJPaJijFV4jPyHw5o0Da5YuntfX0ZbaVl9bnopFCkN+r91FqJPIorMA33Fnx0OUud4ifOCtlHJCCg6RpA6lXcrKJJgFtpDr7WAYBjQtMegU8jiBrHbj18s1Nx9e9SC/9L9w1/4am0gt49DU51EFnvKGcwdCjQS9AwrH4sDbgf0uP9stCfkGIUALMh6wgNAMhsROEx8uHsrEcsdBg8W+ssi7jGZbehEdz0VCgvhnbyrTCjLRJmHzsLRJTApR2UU6ZSMATq4xXg4yxxef00zRbT8lQ8OKAW9OCDGcbyW4yaY1zw3a8kegl+4/OWqs9v6Wv/XpXGse4Hq4dP+aMijdfqrhxageVHMQ7Y0JAjcEFeqxmjzv3ZPbAoFog2+Y8n2eK42G4wE37UEbWJ3DJIP+1rN7oJPnpxOunTnLnu25PXse4Fq4kHKxzq5OqVQ8Rv/2E5IwxHq5iYedBE6Fw0LDYCYgvLFKpb1pUHzHlh/1vTw0ZaJJOdoMZXJbFB7gfU8XQAUwIN9rvkP02cx5mBg1FmJnpU+sjpnhb1YmdorvOZurb9Hp5Co+/lpZye237K8mz06beN8ie9wHvkbQEU+eLkt3TrJiYsJv5YHoyxK8pkCkQEnaBRHIhD0iyIAi6Gi4kEDesFr1wIZCssAjJlO0VCwKL6yTFF2Enr8zMVCLGfwEbH6/27GvtJlS4F0bW+cmj3/7dr/p6pHQ95Bv6hvTwAY/BzkQCoNEmwXSABb4nh8zsOKJEqV2ccfVyaqLofphttKDvvnFimUdbf+7/eD0eC0kB+fs/936j8Vq7ZXo94A783ZQ08e3Bdm/bpKeBws6UoOuSinFalxjkd4UvZn0p/TJbc4GE3/jBs3PvHjj2MjKVmX3Jz1pW9T0NuATTTZaABQcizPVcU+wNjhlbvQb4VXvotEkVJzeY/OtX9f+bdPX076gY0FTw9y1S9fOHy9KH0Rrc21NRToWKQg6Vca2zKNAV8tfGjhe3plAQGCkzJ8cutVRnTAFv9lbwREk100P5YJkr8gDFcjmBpQFC1wnRiUwKfk3wXl3jRvIPJSpHLwk6dh9PWM4gcL/lnNfkdThHNi5z1FzYAtM0zHU7kw6Rm1tn+MzbPBRw4K2kCCh/XbZ1aWtZlEqV7KHO+C2HK8IK4C0Hjg0NgELhe5NWgq/cts/Ewou8cjOGfsrmT5ubKWiv5kZA9fYCNH7kEuwG/snQFF+QCuvDIAVlLAprTJT3K23nuGKI6yyR324uUVVPDdleMCJenr/mhREVy+nij18nqGrkq/VJk0QIeIpGdeTAdKyXFaOeyxApQBGfHI02GlNxnFviLOm/pe2yEmDOhDLu+AXg3M9VZ6CHL8LgEyZ4WB+mPyLOeH0hfnh4rDLNbBcPO6XbZb4rqljOQensOWZ9g3zUaRBdBWZn0yDwnak8HoVwU1g0ozCRVDTOTQJK9BhLIZkNQwyJRpSLXCMUmBrHE1N1fdqusTjPLogmXHhelWPXyMsJqMe32pitXy9XZd54GG5itB629tlaEuQwlHLeNzM7YVjsTHDZfCFzoPM0ZCjp0TiDPEDeKMaqrOis26osYB35T4aEkyF6JJKRedVWTKD1LNVwg9oNXlWcVobrFcRclAKdagPdoWSIxWOr56DkDe5HVdmj9t1VSSR5xia4sPb+YRztVMITitnaDCWibhl4zjmnkywHsEN+/VyhPuqiwi3wo3gZK/1pLjwhBkwEHHf3JkkGLKpXJBGvmMZmhjgRrhydLnk+C7/3BmGDLzr7IGKzuP9Qt0U1qYdA+PVsZulriOGMmPt5qHYg0sDe6LSgHQz+8nkzZdbxt1Wk3DvmdYsm45Dz7GoRtA9Hoq8bjzNEjGPyrdd4yh4qMsq/sVMsM5SDESRkSQA4WZB3SbThQMHct1WcYh+R7GZNgHPDP2OwLK1wFNxwL7RsnW/Em/vc0mmQYM6RYWwSMR1WYt+sMKLQaU3wWiZ3sJCkzi6z6SRgFk6eDd+cNeblWQbwzHDadBFezoz3i2R8hkQ6ocXNr8m3eOgyWagEiaeFjp1S1G+MzCbxQcvFI8HZ0pp1rrNXcwevHaY2V+yBs2DPtDWqb4wEOA5z5f6CjPNOtHOG/usDRhvM2aieowAD6IhbFqITNqc12WG4C7unK+SyLFG8rGMAgJ+cYxR6MVXKDsbna1i/q4hq2snMDDYMwm6mi861MvNwd/mut16GQUWnRncAJff3tknSeYRtMoTjdUxLmAJlrijC+7b2fHeVfY0xLWFRz0R3usRqXahsAdad9TUT1KAr50iFVPsbuxDrGJZJFKtegjdKA310FdIwbm0O6Dae5ALXtGEEGy8BEk2C1jECd5CVn05h7QL+bIaHRf6hN20YcIsULeBI4DdvJgHb9qgrXgGuudAgS/ymfSK2oOKvYBugqvaxnasd5JaXh+l6nIJi9XL5xBnIbxM7f6hQGmB8hf/vRBWVDcltSJOsJ78hDhTmFC8krLK1CYVz+h0Vel+Bk9RWrRkzJONcbAKtzB7NG61BQvU1TV8gV6NBxNZLoEM9KuMwnBQMoFuyX01+IfhZwzM2v2fVYWLmYH9ufjA9aAT9YaB81k8eN0XPswYRJ+9h67bIqQZW3t8sAZvNT0se3i9Xq95HNRhZ84hRJy3P+DjysGrQX9iZXKlVOjva20G4dpGNtfW3HvXTVcnR6vlcNDjy0UEVvM4ZFTFiwg/cO/ww3yMbNI85qMoIgCaNiyok9MpXEC/WXAwTMtOBBITlKyBHcQk4f8BHRUqOc+ilNkdsVjB+RJyMyYMrOFm7iCGl+NhJtVU2naUGjoW4CUf/FjearllReV3pPNtkPzBuUM6w5b3CZg/rjxQBUchE3F9UlYE8D4JbBEBChOYcH0g1GjNO7eUPX5tYMb45WSevZ23OOx3WrXK+dQ1RRYFNpMTzHy6eADV87Ooqj4vDV80j/SzQR2QJp4lFKiWq+CMQkeKTpgbLK6hspZu40FppzRG9Li2zj2LsC50mNulW+WCVaFV/3IwbCPlHxm1PCNs8UPDBPZx8qV4ByForfMRPV2V5bffenEGFYf7q2WrkU4CR455++z/nEs7GkNz5XiniNLmRJJWN0ySMuUMejkcShO0xNm0UNjJBG11L+NcBuArl6qcYVw8+lYfjzPnGePvK+SLNZDMwAS5Ncd58VIz1wH7TZx9rWheCnFXdHhTaiIz/3AKbFeng3do9NBELsHDHlhlva1StaDjPN1tRtDUDGRLm02/vNC9d9NaiQzyqJIh2gT66x6z8a0O8VvIiYkrKBsXc0KrA92O+lmieQnmZ9IsBOdzcX6icGZ3DltV3TmYMX7NBryhitGP7eS58ZDv1Krn035bfRU6MgVYKVfRw14YatP3XuW3GdJwT4In1BnzfzQGLJBjCoEYyO9JRiLvw8a0bWcq5T4AaSp6kEyjCa7+jjuq91CQ7e4XJ3qlsWe2OE3i6WgfV7AEuu9QPlv+HbzfbqMGwehCOBp17/gsdxH8AI1RSYWyIA6EpwvalryfjnFXuywweLWJngD4S24ddpN/d551PVunlhg2dWaKcB7s5m2zLFZ9IWLtCGiUrZct9WDO9tUItTjuzg8yFJ0inMIIP3pBQkx35N7zdWTFzHia3Keyz9CIUlJQhrNgMzyed9CLfaM2qAZD3lhzp8fEtm8RAb7SH0VqgIzEgZITGOEbnQu7PLgXhHPvXqrm1M2SjA5jJ9krwGwUBDElmeL1RjPnDbwr1dKeYYI9QaEjXi8WzQx7ZNikwZLvB1YM4ZSki2hyJP3i+GzFaE+rYkmVN5oN0wB0ohBfHSi/qhPQifAuIizpkRDjglw7vm6ClBkHE6JrQY+KRy+Fceh9W0LPsQsuowSiKj/JpuNWBAcit/AKdA46ZzXOUypY2ZiH3MI3eX7ICJ3jZkMbv3MPrPSDad2hy3t75CTVQqpvfjkHJQGdxtnDfoKGzWPQsbGYUgtc1bSXUIcXSHdCOp3roCeE3k/gEVXgitawzTO5acuYufJ8zflYiCC8r6Q82zll0cnsLMP7BT/R6n5eXng8IBeoCbNw58/deeN8vZpPh71Oq1a9dTrsVssyCzz7zixiMTvNo9H6HkBVIuArm5zjRyxSUlSyMRaZeYeYAQdaFRRjFh7jNlLSsvw8Ih5gTmxaxhQHuGAxgpyoqjiI3larAXr40vx6cd1pYbVwhbfZLA6pST7RznYS6ELbTC87NWXF7QtUVW7aKu49SBXVzYhRERMpwYdrwquHlVkU5RQxGRPAcCi8rkh4YIklVp0zimqcDna4hsTQn9TuJwRu18U53mjGTrJz1VidFpfcL1wqi8xwsGwDa4TO3HxxdnK0nE9GfKd2G96WiLV1npJrUcyqHPyk0D98/U1llWd1hwx0fScn9NCujCaYSI028AkZ4AIdqRQMpQ20bKEl669LZx6aXPAMJjuEB85ws3qtcAKXor6nFgnG5kVY2Q7MsDE6tFpDbN/4vFsxbI5SQ78jnSN/o+LyDUriE5dhD0mO8/p1sKEFpkIhM0Tv1DuYc8iXB6keVboT/8plRnicBw9usz/TE+UVeLsE0KtqZYeEQFHjTGgmTKXauXucJvIVvTjdVo1QBmBUPRvuR/BimySha2tEqlIIBmvxZbQmGK+fuAb7RxQ59oEz0KL0KhB1OEkJuD8DVIEO27V6wNHvrdFvM/pQIA2XKAYs/jFJLQ62pjerpopSEqdplGLRVvp7nV6vEYWb9cS9MIw7Aon9zGw8lFjQrAv2dazbT3Oxep/H8ITlRgXeEnerXbzoxYimULRTQftVTskaKcV8VaAhllXTkkHTh/oS6SKoUaarKB84nSqvs6GZrY5lPjEgOIZ6vlethJdh2ov3337r+WkMuDabJ6O38D1DExO84ePvnTj/8KugT1j0C3TiHyDofG6OstuVTOt3wcE8dgwspKh8iJlvPsV69BMWOrQe7tnEE0+NbcsSOpTWbT84gZiIzWDzKGW9vUqiHXlZyBOOAc+Sk3NdV7iW2enw9DzXBfg+Y9j1nfnefX/3zq0bVyydf3LByZ7utubGmor7wK2ma8Hky8qmLAzLGNb3r0kCy2ea6YOaT5uYI0L1NkTvWnJoSWaSEapXKiTsauBej7Bs5ijU0iCrjj4IwF2FyYLk4v8fmePFl6sqCbsfty1uqKt97MHnH2q5pygRtxna8eYso8s5PZo24r4x+0UofT1FYtzQ+4oBF88J4uYJwXhjQvdLA+Y0PUqligdpzMNigFf0tQ/nqNVTSlnnjo8+geCzny3dNL+/rubyYrPiO/lsW9sMKNOq+87EU0snI9BNNQORINFNI2uT6JHACEEQCogpjsh18ekB/JkF32evzJ7/h5v1qlEwngtPl6OEEkBV0mZjItz3e9Y2VYARa5Pc8OVte/FHOrFr/bxEGrjKHVLV2x3ezvHhYOjrKroOLlqRlXbesP9COE2alY4KuUJo3K2Wo8VE9vZJePfbzyzbu1c4Dxo0Jdf0jAda90n0ehxLqeFKOGMQ0rZsqkyALygL3bOesvTpl2sie+JW5x0pla4CuuTSMSpT5ngN51IRNm/etMp1ph1SO19NRD6zTcdUhFGElkRqMRHjtX2gpJXb55htTZtowmd0W4VTrLGbsTPEFf8L4ztVZggjdPDGWwH+77zVs7B3YX1t1QN33n56khQ+bdjnX+t203pxVbnqdJdF1RDq6m3u2Ja3UqtPSQlfO446+f56Snvh5T0kfdssUnUSnq7RuldYr5CqKVbJ+ZR71Z6+KWA7ttai4uhWW7Whg84HNybf6TTYcO8b6Bbdx+/18b8wRRUy+0g36O3yX3y2dPH8/p6uzo6Wpoa6qgdvv1VYzEb8T93NPdOtmb3CI68upMugdBtAJh4V5ArMh/WN4jks88clm2654O9ZQlU6urxL5yJ66vEbsd6fclYPZXX/vQsN95/yVL0/vnyHsL4su0dB9lfTQ2Dpkp/ScUI92WalYdX4HZpjoW4WtruW/eUNSZq1OkSn/pSOkgwiScYAugNukadA+3hqWaNFg2oXPWkHqDvd+hU9Y+pn0Kvse9hQ2SdKL/UwJvtvWD1Oi4804DrXDHzDruFmg/Wbbzo5Jvx67LFDB/bu3rFt65YNgwNrli7p6aoYHx2c/cKcF7o722a1z8p9VR63Vgra+xLyuYSq5RQedHLM5r9XYxSCv38pVenW8SGgmNA8oKfqhb4i9dMWPHbc0lqwBD2fXZHAEqWvjNSlat11QritEZarOVw2AjP6Tqoger2D/g/g6In+YrBoYKlw2K2XdZlE3TKw6UxP/gfvj7qYk7H6cN8uCp5qOhwLu0Jb6sG7YgEc54rn7kCx5Epi3Nsp5DerMrfZpKfKg6hESbc+B4j5i8kizWaDjhrBfoo94qEOHTRE2ofrWRX6lJ0NOjs4WIKFU/1LGoO+NmWFDT/bo1ZGBNwVaMVCHA7KIkem4yrtfoaATY1dJCa6qF0GTL6BFY8lVgJPamF2iH5m1vfZP1NdekByonicqpHTDCX7D3mcCam/Rdef3Pdc6OXut119Q98rSy1LBRx2BN1Bd8B5py7/ueNS5DpDkX0Mdr0e+t6Ksnt5cs3Zu3tvj30fPzP9829pL+Qd320p9xmnRajbD7bXH5hKQvVo9ZOkwIPbiWwiznPclHmG6qGcaIQ5JRVfdKPpHizEdi4MA1mdySdebagpvFWYj4b9HtfBWrShqBJ/11an5Icy3PZSAUYTRlrdW+b2pTfTsSJ85BLK4lFjf2zLjojeyMzkNZGu/JzUvY/TUgpSicAlUCAxd7ZlW+tB3eu4Eo+UQNqBPc1yOW8h+szWEqsckA51SiVr773/vlIRwec+6e8t67i/4+asnOEmxWVpCdfQzdu1d4PTFekRFx9W4dLn6GpZBor3hN+bN8/SN1SuOhJUz7BiK6h9TrvvULV8eEdQuEykkedY/6iHaqXlbcl4w4vcjsBHnh3ixp67EMw4P7m/sflJU/a0DEjAGLw4kUywTgYnzBJNlg5k82bXHa1X84lBf7utTS03rX1XfvL5f7MmlCXjJpNGo7Y7GtX+REwDptGIy+I7JrThBv3nUQT3IXiCjacSXkOgL0V0wvPx6iWkbQDuMwznSAuugW0fnEpCMqq5B1fAuUGaYhKTDeNdUUnLeitBsd6xEoAHebLStqLtJJ4z9q0Q8XIzElniz4vareUxRTPDhF2BeMrCdl3kr4SoJGKEO+FOjJSAp7/dgh7dsC0GmlYliBooTivtZWxIhY4jJPdC7DDhHoVPbhCvFlxaOjhOmdPZCJkBs6OICgmydoV1VnNmyPKgWq0BZlXVHHhcL7g4Hw7AkLZ33XH+5MWTq+XgbHiWy3TtE3isxbrzoLOtKzNGIMgTZ1ja3GgBFfmBJLCAC5YJSqhTINIEjZqTIaChag24e8abU1jOf8VmY+ro2kclruupa9Pxi3xKfJXb9jfr8Zhw+ubN1Xg1Xi3n7WYi1lR5ajFNocMer6mWX7hHdSwdS4B75mAzNwUDPSqw/Gw8YyIJjdweHZIZGjPH8kSA410iSgSVcujY6X63UTdidDfLc8Wv6kY1U1H4rAU/Kw7lBYNyzKbxfQJMJEJu6+6n4tFylEA6bf08gui12xNWjM+PeRLCnzn3+yzTFoBw/KPqmZmJCv5bqrgfHOr+cxfvyCoZu7VSaA48BKEZhaZoF4tAMz/Yt0Tkseiar9ASMfQLNKvobOcWajd3g90L3IeXgIjcwczQZ+GVdCQatKQq9n0NaxoNFtK2g31XnjAcSa/cL8s80IiYBdo7XQwnpDGLtQL7bvcbCwrv/nhP0uIvF60OEHpe3N2/Vqp9o81dJHzC7Z0aJS3h7KJWNU8PKe2ezxbvLLNV8N5TI9KOUUb/sWD2z3n/Vl2qzi1oKde+8uWnEPB5/+7F83t3bt64eP7UiX17tmxe/WvNr/7etpa6ZQvnDw60tzbUVZYnYsGA22ky2BsG71oFD8nQByQjfkmneC8fO4sqe9kwwGUp7nmK0N5gssQxPSsRFmaj9Acrwp6ys1DcPMf1qhQZMMZ2gcUjHWeFKEnr5utixxw4sc1DEtb7feRhwvyF6r5H+u4p4rubjLn28xt3vuajbceXq+UEcWUtMF2g3q6cd+2FlbOX89N4GunuDw4ELGDJ3nc2NwiTXTuabgTZfGmYn3CPaEc1HaUCqJaADi9ySc2yi/KojdskipF9Za/0hPhPbv99C1Z2bIwqMtTqTBVxF7/ZYV9TZbIiZfzmUjnTWMWdKsO3DnPdNoHYXWyJ+Ay+RZFt0pIpI5UtAt4ELTVdru5uQYeg9xl0BA17CfXQljx7+/WNs6PD9Wwy6HU79Vrp3DVZEgaObTGi5OgN3vDxvp1hfNYBXxuflb8vhIqsTmK7q109YcbhX1Wt2L0mw2Gfp9ScCmUY6OdrXD7q/PixciXGkR0NIOObIzUMaTgYkTC4gx5h70Pf+69M0f7csRG2Tj3LAL62Sm04Sar4fUc5FAX/DIh4V/ypB/vVgFD7iTJ+78ySAYA/DYIVuvsWm81v7o5xr5u9cjv81ahAAoSJ1rNF1X7cdnEZHLeF2NUL0rQvYxeDdkz/VVTFyi+TQLSIEgmkQ5siw0DE9K6CzKG1qiYQCgvfgowh9ZhRCI+yxoE0MEZ+N8t1NThPWPm5G8Sd4zDLCSYrntwDwhmWkRtBALAhVFF0AKlWNxBlxAAZawRpZAmQOshfoF1UCXQXcd/rfnJDuCQiZoQYzny1N5zPMmpzzv9Pv6xFZVlsGfENrY1WnD4AOkutlD0AFvsm/G9+B7zVIPsU6tEICWo8rUeW8vb9PH3/Wbje9pFi/xRcvLe5t9/ccLTzyuJ3SKQdU0tNeb8uLQ09U+m2YD86IO4/eIGK8HQVWzYNzfoMNlxYnGfaBU6ja6anz1/AcK9aaNmBllXbvwDQd+BbrqIb+atXLhw5xMnrVyM3d8iB/cl+A3duw7kL9zb34QK6WLhw/ALuQ3bb3LoLfPktbotjr5Nld4cB38+wpvp3sNTDAc6sogH2hdEA9w6Gz2BsogGunY/fweVjNMCprv4OTtTxUCK7dx++a5Otl4IBNKE5/MsDLyXG2oEz08sbq7/lz7EOvOHO+lwuGJPZVbPFPM90sPbvcGf3NnkZ3ewfz7s9d83OFwl1G/u8i55vO3P5Zvo5oiu8mym266dNhBN9Xj9HXz472Z5+5nxyotLhgHy8/jmdEh/sTHg6+BedQwZ8lBDo5d3bp70lvCk8HV4Xnvlf6UR4JNwrN+S4HJX9slfWspLMnqRB3/rS+0Z7maKH3e/cwjq/sA51oF1tb6A1LW5hnXXUWksN1VVSUdnNLK2UIgvPLddsss4s0/Q7m0FnEyeMEwuREA5/+N1JJ7zpNS963jMOWWets8w303QTjDPGaD1001F79dRRqIo0SIEA/PHGK3eMuOaKIScdcsAWm6y1ynz9qlXKlS1FslAh/PhwFuLmpKEmQeNgAGASNMkfQbjjiWCvuvln215kFLpEICHztwgn2RepdIOf607wWkrjP+qYHxlPkf+7CUczfH73QLCWiL0DFi5IOwY/ok7XIY/9jm84+Tw3v4waKBiHwuHP538++uGAkH91wemwMFOyMAn3cRxcCAvE4ugL3oDh6IF5u60Kmkvuz3TVV/zfHHt1o4swfmSewXs2D+qs4+DH94i5Brt/uCrEAABc9lftZSI6he38P8HGxgAAPHkxZN21f98j+Kv19wCPhmuQA8hQDFPFv1Kf4c1lon/mIF19KL3NR5zhXNxvCl/emwTfNg0Q5x6y4J8rd0jJvPt5h54XUd1rY4+gFwmWKAEpcZCiCTdeqGQOIt+3Iml316UONx9y/CGXAXCENxrPS1Zyn3YIgH7dWPVjUEdvbNCUhwu5yVGUfxaFoGLubkUinmRgWyfu3cQD8hhHq6ZjXbybmsWNEZYlgcnT2gSp0lLPSJ6Mhzow/WRWA10niT/OXmVXQowFgTAkICgItHMHqwqCly8gABsBpH/ObMIAKZFSHis0sYMsIZ7YkRcmsK4M+C5hxRh/eNAlBiqtu1Vi8qqMqDx6fIESJNWDZXkT5D7jBBAYu5uIlL7YURIt1BHjiC+2IQNtu6kmhFkUPaknYn8wTSYAroWfpWjnDSyLOKQddgWRd089ud1yEhNPWrKJsISR22j5m5ZfGY0eRAY3LQKQyhwopcjMwUqMRwEpKda99qJRV6KufKVhhCzeneTD9EtWnpOdUWZWPDlVQyCwYomKoPnYOAt7vQY39QKIsYmqYDZQTbxQPuRNJ4m3tulYZQCt7EMUzbcQMLilPKP3NnEmKUzld3fIvjx8laPaTScO+PMHdgaxG1wCzXg1KzEpCDQTRECSmREZI77JzhGyBbDYeIAeNmYVUByxP+9INSSB8PAgd04pC3JCRdowlQMCG3FcDtBFt6Fmx03xATC5ErFp8zkgOn7oIQDGFplx0FdkKLVNpwegfvuOhwAQAISZMHBCBQDsDEF8GcTyC1D3+JdhrJ3/MpzMgS8j8RVlk7fdeTbLJ3NAtjK9pUgpx3FamJmhRI4i7Stlls+RX+wht7OoyWq+gpM9w+0ysyvqpKmsGWKX83aa2dEiS9KPLjSLnIczgdsvoM5qz6Tt8pIvlO19s5T5ZvP5Xj7na4hamZ6JvFo4nxQatl+tX10NqlZCuZdCRaoNkFnW+HLeLJO51Op6mFFTmZ3RdGFg50JmpMtIiTLbOird1DbbnyWHly+X7nY3TwUxo9iFVso3w0wLsRa2eVOVvWCI6fCtKucg8Ft1DIAFMYDx5sOXH38BAgUJ9p8QocKEixApynTRYsSKEy9BoiQ6DIxMzCysbOwcnFzcPLx8cvnlCcgXFFKgUBEuDnIsI5YXzUH5cBYrEebBk5cmzVq0atOuQ6cu3Xr0SpYiVdroTPiPPJmLMZNYSpn7LBqvc34iHnbQfgdou2bIae99MO5/E776FhxMhQTJYMxHk7ZJlyHTXpnVfHNz5clXYFYDQDEaDeV+paoxC4nMmVurTr0G/aNd8FO3OBSwymprDVhn0BZb7bDTLrvtsdc+Rx0OAU465axzzrvoksuujKmBvDGeBl/5luNuu+Pds/4HwD/EOEzwaxlYYoUd7KJDT/+WjyVWGLB28/nBgFpbLItMDM5xu6PBoNsX8Qa+aAwc47hPESntHRufM7+X1dk9Md77XyRJc+b4zpKIFOXOd3O8Xk8u3jM0Pg4luFnKer9PRCoPTRxDzDbxPXfeenZ+5wspLVX7k8t98OTEK4lZLcmDt912Kcu3Ji4BL36H/86sf0ngp5rd5O2qN733lxA++xmOmjxd8oFjf4tEO2PvJC6/WiI4pANvnD77W+aeIv+DkRYrXw3uss3dtv8gwH0/7PnudOwvsH3dsae1gPeHHTDFjwsa5pfL59P+tFMPnN5zEfUyHj6U38eCPbpkqS75W+WceM8P6An/JM5MuO8IAA==
OFFLINE_FONT_festive_400_woff2
chmod 0644 "$FONT_ASSET_DIR/festive-400.woff2"
base64 -d > "$FONT_ASSET_DIR/pinyon-script-400.woff2" <<'OFFLINE_FONT_pinyon_script_400_woff2'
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
OFFLINE_FONT_pinyon_script_400_woff2
chmod 0644 "$FONT_ASSET_DIR/pinyon-script-400.woff2"
base64 -d > "$FONT_ASSET_DIR/mountains-of-christmas-400.woff2" <<'OFFLINE_FONT_mountains_of_christmas_400_woff2'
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
OFFLINE_FONT_mountains_of_christmas_400_woff2
chmod 0644 "$FONT_ASSET_DIR/mountains-of-christmas-400.woff2"
base64 -d > "$FONT_ASSET_DIR/mountains-of-christmas-700.woff2" <<'OFFLINE_FONT_mountains_of_christmas_700_woff2'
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
OFFLINE_FONT_mountains_of_christmas_700_woff2
chmod 0644 "$FONT_ASSET_DIR/mountains-of-christmas-700.woff2"
# END_OFFLINE_FONT_BUNDLE

cat > "$TRANSCRIPTION_ADMISSION" <<'PY_TRANSCRIPTION_ADMISSION'
#!/usr/bin/env python3
"""Pure, bounded admission for one inert transcription request.

The request mapping is closed and immutable.  Admission returns metadata-only
state and never performs work outside this module.
"""
from __future__ import annotations

import json
import re
from collections.abc import Mapping
from types import MappingProxyType
from typing import Any, Final


MAX_SERVICE_ID_BYTES: Final = 64
MAX_REQUEST_ID_BYTES: Final = 128
MAX_REQUEST_BYTES: Final = 512
MAX_EVIDENCE_BYTES: Final = 2048

TRANSCRIPTION_REQUEST_FIELDS: Final = (
    'service_id',
    'request_id',
    'push_to_talk',
)
STT_TRANSCRIPTION_REQUEST_FIELDS: Final = frozenset(TRANSCRIPTION_REQUEST_FIELDS)
_TRANSCRIPTION_REQUEST_FIELD_SET: Final = STT_TRANSCRIPTION_REQUEST_FIELDS
_TRANSCRIPTION_EVIDENCE_FIELDS: Final = frozenset({
    'service_id',
    'request_id',
    'push_to_talk',
    'request_valid',
    'execution_enabled',
    'request_queued',
    'audio_accessed',
    'transcription_started',
    'status',
})
_SERVICE_ID_RE: Final = re.compile(r'^[a-z0-9][a-z0-9._-]{0,63}$')
_REQUEST_ID_RE: Final = re.compile(r'^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$')
_UNSAFE_IDENTIFIER_RE: Final = re.compile(
    r'(?:password|passwd|secret|token|credential|bearer|api[_-]?key|apikey)',
    re.IGNORECASE,
)


class STTTranscriptionRequestError(ValueError):
    """Raised when a transcription request is not the closed contract."""


def _fail(message: str = 'transcription request is invalid') -> STTTranscriptionRequestError:
    return STTTranscriptionRequestError(message)


def _bounded_json(value: Mapping[str, Any], limit: int, message: str) -> None:
    try:
        encoded = json.dumps(
            dict(value),
            ensure_ascii=True,
            allow_nan=False,
            separators=(',', ':'),
        ).encode('utf-8')
    except (TypeError, ValueError, UnicodeEncodeError) as exc:
        raise _fail(message) from exc
    if len(encoded) > limit:
        raise _fail(message)


def _identifier(value: Any, field: str, pattern: re.Pattern[str], maximum: int) -> str:
    if (
        not isinstance(value, str)
        or not value
        or not value.isascii()
        or len(value.encode('utf-8')) > maximum
        or pattern.fullmatch(value) is None
        or _UNSAFE_IDENTIFIER_RE.search(value) is not None
    ):
        raise _fail(f'{field} is invalid or exceeds its bound')
    return value


def _request_values(value: Any) -> dict[str, Any]:
    if not isinstance(value, Mapping):
        raise _fail('transcription request must be a mapping')
    try:
        keys = list(value.keys())
        if len(keys) != len(set(keys)):
            raise _fail('transcription request contains duplicate keys')
        values = dict(value)
    except STTTranscriptionRequestError:
        raise
    except (TypeError, ValueError) as exc:
        raise _fail('transcription request is not a bounded mapping') from exc
    if set(values) != _TRANSCRIPTION_REQUEST_FIELD_SET:
        raise _fail('transcription request fields are not allowlisted')
    _bounded_json(values, MAX_REQUEST_BYTES, 'transcription request is oversized')
    _identifier(values['service_id'], 'service_id', _SERVICE_ID_RE, MAX_SERVICE_ID_BYTES)
    _identifier(values['request_id'], 'request_id', _REQUEST_ID_RE, MAX_REQUEST_ID_BYTES)
    if values['push_to_talk'] is not True:
        raise _fail('push_to_talk must be the real boolean true')
    return values


def validate_transcription_request(payload: Mapping[str, Any]) -> MappingProxyType:
    """Return the exact immutable request mapping after pure validation."""
    values = _request_values(payload)
    return MappingProxyType({field: values[field] for field in TRANSCRIPTION_REQUEST_FIELDS})


def build_transcription_request_evidence(request: Mapping[str, Any]) -> MappingProxyType:
    """Return only bounded metadata for the exact immutable validated request."""
    if type(request) is not MappingProxyType:
        raise _fail('transcription request must be the immutable validated result')
    values = _request_values(request)
    evidence = {
        'service_id': values['service_id'],
        'request_id': values['request_id'],
        'push_to_talk': values['push_to_talk'],
        'request_valid': True,
        'execution_enabled': False,
        'request_queued': False,
        'audio_accessed': False,
        'transcription_started': False,
        'status': 'disabled',
    }
    if set(evidence) != _TRANSCRIPTION_EVIDENCE_FIELDS:
        raise _fail('transcription evidence fields are not allowlisted')
    _bounded_json(evidence, MAX_EVIDENCE_BYTES, 'transcription evidence is oversized')
    return MappingProxyType(evidence)


admit_transcription_request = validate_transcription_request
transcription_request_evidence = build_transcription_request_evidence
validate_stt_transcription_request = validate_transcription_request
build_stt_transcription_request_evidence = build_transcription_request_evidence


__all__ = [
    'MAX_EVIDENCE_BYTES',
    'MAX_REQUEST_BYTES',
    'MAX_REQUEST_ID_BYTES',
    'MAX_SERVICE_ID_BYTES',
    'STTTranscriptionRequestError',
    'STT_TRANSCRIPTION_REQUEST_FIELDS',
    'TRANSCRIPTION_REQUEST_FIELDS',
    'admit_transcription_request',
    'build_stt_transcription_request_evidence',
    'build_transcription_request_evidence',
    'transcription_request_evidence',
    'validate_stt_transcription_request',
    'validate_transcription_request',
]

PY_TRANSCRIPTION_ADMISSION
chmod +x "$TRANSCRIPTION_ADMISSION"

cat > "$ROLLBACK_ADMISSION" <<'PY_ROLLBACK_ADMISSION'
#!/usr/bin/env python3
"""Pure, bounded admission for one inert client-service rollback request.

Admission returns immutable metadata only.  It never performs rollback or any
other local, process, network, filesystem, or hardware operation.
"""
from __future__ import annotations

import json
import re
from collections.abc import Mapping
from types import MappingProxyType
from typing import Any, Final


MAX_SERVICE_ID_BYTES: Final = 64
MAX_ACTIVATION_ID_BYTES: Final = 128
MAX_REQUEST_BYTES: Final = 192
MAX_EVIDENCE_BYTES: Final = 2048

ROLLBACK_REQUEST_FIELDS: Final = ('service_id', 'activation_id')
CLIENT_SERVICE_ROLLBACK_REQUEST_FIELDS: Final = frozenset(ROLLBACK_REQUEST_FIELDS)
_ROLLBACK_EVIDENCE_FIELDS: Final = frozenset({
    'service_id',
    'activation_id',
    'request_valid',
    'execution_enabled',
    'request_queued',
    'rollback_executed',
    'state_changed',
    'status',
})
_SERVICE_ID_RE: Final = re.compile(r'^[a-z0-9][a-z0-9._-]{0,63}$')
_ACTIVATION_ID_RE: Final = re.compile(r'^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$')
_UNSAFE_IDENTIFIER_RE: Final = re.compile(
    r'(?:password|passwd|secret|token|credential|bearer|api[_-]?key|apikey)',
    re.IGNORECASE,
)


class RollbackRequestError(ValueError):
    """Raised when a rollback request is not the closed contract."""


ClientServiceRollbackRequestError = RollbackRequestError


def _fail(message: str = 'rollback request is invalid') -> RollbackRequestError:
    return RollbackRequestError(message)


def _bounded_json(value: Mapping[str, Any], limit: int, message: str) -> None:
    try:
        encoded = json.dumps(
            dict(value),
            ensure_ascii=True,
            allow_nan=False,
            separators=(',', ':'),
        ).encode('utf-8')
    except (TypeError, ValueError, UnicodeEncodeError) as exc:
        raise _fail(message) from exc
    if len(encoded) > limit:
        raise _fail(message)


def _identifier(value: Any, field: str, pattern: re.Pattern[str], maximum: int) -> str:
    if (
        not isinstance(value, str)
        or not value
        or not value.isascii()
        or len(value.encode('utf-8')) > maximum
        or pattern.fullmatch(value) is None
        or _UNSAFE_IDENTIFIER_RE.search(value) is not None
    ):
        raise _fail(f'{field} is invalid or exceeds its bound')
    return value


def _request_values(value: Any) -> dict[str, str]:
    if not isinstance(value, Mapping):
        raise _fail('rollback request must be a mapping')
    try:
        keys = list(value.keys())
        if len(keys) != len(set(keys)):
            raise _fail('rollback request contains duplicate keys')
        values = dict(value)
    except RollbackRequestError:
        raise
    except (TypeError, ValueError) as exc:
        raise _fail('rollback request is not a bounded mapping') from exc
    if set(values) != CLIENT_SERVICE_ROLLBACK_REQUEST_FIELDS:
        raise _fail('rollback request fields are not allowlisted')
    _bounded_json(values, MAX_REQUEST_BYTES, 'rollback request is oversized')
    return {
        'service_id': _identifier(
            values['service_id'], 'service_id', _SERVICE_ID_RE, MAX_SERVICE_ID_BYTES
        ),
        'activation_id': _identifier(
            values['activation_id'], 'activation_id', _ACTIVATION_ID_RE,
            MAX_ACTIVATION_ID_BYTES,
        ),
    }


def validate_rollback_request(payload: Mapping[str, Any]) -> MappingProxyType:
    """Return the exact immutable request mapping after pure validation."""
    values = _request_values(payload)
    return MappingProxyType({field: values[field] for field in ROLLBACK_REQUEST_FIELDS})


def build_rollback_request_evidence(request: Mapping[str, Any]) -> MappingProxyType:
    """Return bounded metadata for the exact immutable validated request."""
    if type(request) is not MappingProxyType:
        raise _fail('rollback request must be the immutable validated result')
    values = _request_values(request)
    evidence = {
        'service_id': values['service_id'],
        'activation_id': values['activation_id'],
        'request_valid': True,
        'execution_enabled': False,
        'request_queued': False,
        'rollback_executed': False,
        'state_changed': False,
        'status': 'disabled',
    }
    if set(evidence) != _ROLLBACK_EVIDENCE_FIELDS:
        raise _fail('rollback evidence fields are not allowlisted')
    _bounded_json(evidence, MAX_EVIDENCE_BYTES, 'rollback evidence is oversized')
    return MappingProxyType(evidence)


admit_rollback_request = validate_rollback_request
admit_client_service_rollback_request = validate_rollback_request
rollback_request_evidence = build_rollback_request_evidence
validate_client_service_rollback_request = validate_rollback_request
build_client_service_rollback_request_evidence = build_rollback_request_evidence


__all__ = [
    'CLIENT_SERVICE_ROLLBACK_REQUEST_FIELDS',
    'ClientServiceRollbackRequestError',
    'MAX_ACTIVATION_ID_BYTES',
    'MAX_EVIDENCE_BYTES',
    'MAX_REQUEST_BYTES',
    'MAX_SERVICE_ID_BYTES',
    'ROLLBACK_REQUEST_FIELDS',
    'RollbackRequestError',
    'admit_rollback_request',
    'build_client_service_rollback_request_evidence',
    'build_rollback_request_evidence',
    'rollback_request_evidence',
    'validate_client_service_rollback_request',
    'validate_rollback_request',
]

PY_ROLLBACK_ADMISSION
chmod +x "$ROLLBACK_ADMISSION"

cat > "$STATUS_ADMISSION" <<'PY_STATUS_ADMISSION'
#!/usr/bin/env python3
"""Pure, bounded admission for one inert client-service status request.

The contract returns immutable metadata only. It never starts, inspects, or
controls a local service and never accesses host resources.
"""
from __future__ import annotations

import json
import re
from collections.abc import Mapping
from types import MappingProxyType
from typing import Any, Final


MAX_SERVICE_ID_BYTES: Final = 64
MAX_REQUEST_BYTES: Final = 80
MAX_EVIDENCE_BYTES: Final = 1024

STATUS_REQUEST_FIELDS: Final = ('service_id',)
CLIENT_SERVICE_STATUS_REQUEST_FIELDS: Final = frozenset(STATUS_REQUEST_FIELDS)
_STATUS_EVIDENCE_FIELDS: Final = frozenset({
    'service_id',
    'request_valid',
    'execution_enabled',
    'request_queued',
    'health_requested',
    'process_started',
    'service_healthy',
})
_SERVICE_ID_RE: Final = re.compile(r'^[a-z0-9][a-z0-9._-]{0,63}$')
_UNSAFE_IDENTIFIER_RE: Final = re.compile(
    r'(?:password|passwd|secret|token|credential|bearer|api[_-]?key|apikey)',
    re.IGNORECASE,
)


class StatusRequestError(ValueError):
    """Raised when a status request is not the closed contract."""


ClientServiceStatusRequestError = StatusRequestError


def _fail(message: str = 'status request is invalid') -> StatusRequestError:
    return StatusRequestError(message)


def _bounded_json(value: Mapping[str, Any], limit: int, message: str) -> None:
    try:
        encoded = json.dumps(
            dict(value),
            ensure_ascii=True,
            allow_nan=False,
            separators=(',', ':'),
        ).encode('utf-8')
    except (TypeError, ValueError, UnicodeEncodeError) as exc:
        raise _fail(message) from exc
    if len(encoded) > limit:
        raise _fail(message)


def _service_id(value: Any) -> str:
    if (
        not isinstance(value, str)
        or not value
        or not value.isascii()
        or len(value.encode('utf-8')) > MAX_SERVICE_ID_BYTES
        or _SERVICE_ID_RE.fullmatch(value) is None
        or _UNSAFE_IDENTIFIER_RE.search(value) is not None
    ):
        raise _fail('service_id is invalid or exceeds its bound')
    return value


def _request_values(value: Any) -> dict[str, str]:
    if not isinstance(value, Mapping):
        raise _fail('status request must be a mapping')
    try:
        keys = list(value.keys())
        if len(keys) != len(set(keys)):
            raise _fail('status request contains duplicate keys')
        values = dict(value)
    except StatusRequestError:
        raise
    except (TypeError, ValueError) as exc:
        raise _fail('status request is not a bounded mapping') from exc
    if set(values) != CLIENT_SERVICE_STATUS_REQUEST_FIELDS:
        raise _fail('status request fields are not allowlisted')
    _bounded_json(values, MAX_REQUEST_BYTES, 'status request is oversized')
    return {'service_id': _service_id(values['service_id'])}


def validate_status_request(payload: Mapping[str, Any]) -> MappingProxyType:
    """Return the exact immutable request mapping after pure validation."""
    values = _request_values(payload)
    return MappingProxyType({'service_id': values['service_id']})


def build_status_request_evidence(request: Mapping[str, Any]) -> MappingProxyType:
    """Return bounded metadata for the exact immutable validated request."""
    if type(request) is not MappingProxyType:
        raise _fail('status request must be the immutable validated result')
    values = _request_values(request)
    evidence = {
        'service_id': values['service_id'],
        'request_valid': True,
        'execution_enabled': False,
        'request_queued': False,
        'health_requested': False,
        'process_started': False,
        'service_healthy': False,
    }
    if set(evidence) != _STATUS_EVIDENCE_FIELDS:
        raise _fail('status evidence fields are not allowlisted')
    _bounded_json(evidence, MAX_EVIDENCE_BYTES, 'status evidence is oversized')
    return MappingProxyType(evidence)


admit_status_request = validate_status_request
admit_client_service_status_request = validate_status_request
status_request_evidence = build_status_request_evidence
validate_client_service_status_request = validate_status_request
build_client_service_status_request_evidence = build_status_request_evidence


__all__ = [
    'CLIENT_SERVICE_STATUS_REQUEST_FIELDS',
    'ClientServiceStatusRequestError',
    'MAX_EVIDENCE_BYTES',
    'MAX_REQUEST_BYTES',
    'MAX_SERVICE_ID_BYTES',
    'STATUS_REQUEST_FIELDS',
    'StatusRequestError',
    'admit_client_service_status_request',
    'admit_status_request',
    'build_client_service_status_request_evidence',
    'build_status_request_evidence',
    'status_request_evidence',
    'validate_client_service_status_request',
    'validate_status_request',
]

PY_STATUS_ADMISSION
chmod +x "$STATUS_ADMISSION"

cat > "$STATUS_REPORT_ADMISSION" <<'PY_STATUS_REPORT_ADMISSION'
#!/usr/bin/env python3
"""Pure admission for the client's metadata-only status snapshot."""
import json
import re
from collections.abc import Mapping
from datetime import datetime

MAX_REPORT_BYTES = 256 * 1024
MAX_CAPABILITIES = 8
MAX_ADDONS = 64
MAX_DETAIL_BYTES = 160
MAX_ERROR_BYTES = 96

_ALLOWED_FIELDS = frozenset({'at', 'addons', 'capabilities', 'services', 'error'})
_ALLOWED_CAPABILITIES = frozenset({
    'render_only',
    'camera_capture',
    'microphone_capture',
    'local_inference',
    'client_service',
})
_ALLOWED_STATES = frozenset({'available', 'unavailable', 'disabled'})
_ADDON_STATES = frozenset({'verified', 'verified_cached', 'failed'})
_ADDON_FIELDS = frozenset({'id', 'version', 'state', 'entrypoint', 'error'})
_ADDON_ID_RE = re.compile(r'^[a-z0-9][a-z0-9._-]{0,63}$')
_ADDON_VERSION_RE = re.compile(r'^[a-z0-9][a-z0-9._-]{0,63}$')
_TIMESTAMP_RE = re.compile(r'^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$')
_FORBIDDEN_DETAIL_MARKERS = ('password', 'credential', 'secret', 'token', '://', '/')


class StatusReportError(ValueError):
    """Raised when a status snapshot crosses the inert report boundary."""


def _bounded_text(value, maximum, field):
    if not isinstance(value, str) or not value or len(value.encode('utf-8')) > maximum:
        raise StatusReportError(f'invalid status report {field}')
    if any(ord(character) < 0x20 or ord(character) == 0x7F for character in value):
        raise StatusReportError(f'invalid status report {field}')
    return value


def _validate_capabilities(value):
    if not isinstance(value, list) or len(value) > MAX_CAPABILITIES:
        raise StatusReportError('invalid status report capabilities')
    seen = set()
    for capability in value:
        if not isinstance(capability, Mapping) or set(capability) != {'id', 'state', 'detail'}:
            raise StatusReportError('invalid status report capability shape')
        identifier = capability['id']
        state = capability['state']
        detail = capability['detail']
        if identifier not in _ALLOWED_CAPABILITIES or identifier in seen:
            raise StatusReportError('invalid or duplicate status report capability')
        if state not in _ALLOWED_STATES:
            raise StatusReportError('invalid status report capability state')
        detail = _bounded_text(detail, MAX_DETAIL_BYTES, 'capability detail')
        lowered = detail.lower()
        if any(marker in lowered for marker in _FORBIDDEN_DETAIL_MARKERS):
            raise StatusReportError('unsafe status report capability detail')
        seen.add(identifier)


def _validate_addons(value):
    if not isinstance(value, list) or len(value) > MAX_ADDONS:
        raise StatusReportError('invalid status report addons')
    seen = set()
    for addon in value:
        if not isinstance(addon, Mapping) or set(addon) - _ADDON_FIELDS:
            raise StatusReportError('invalid status report addon shape')
        identifier = addon.get('id')
        state = addon.get('state')
        if not isinstance(identifier, str) or not _ADDON_ID_RE.fullmatch(identifier):
            raise StatusReportError('invalid status report addon id')
        if identifier in seen:
            raise StatusReportError('duplicate status report addon')
        if state not in _ADDON_STATES:
            raise StatusReportError('invalid status report addon state')
        version = addon.get('version')
        if version is not None and (
                not isinstance(version, str) or not _ADDON_VERSION_RE.fullmatch(version)):
            raise StatusReportError('invalid status report addon version')
        entrypoint = addon.get('entrypoint')
        if entrypoint is not None:
            if (not isinstance(entrypoint, str) or entrypoint == 'client/' or
                    not entrypoint.startswith('client/') or '\\' in entrypoint or
                    '..' in entrypoint.split('/') or
                    any(ord(character) < 0x20 or ord(character) == 0x7F for character in entrypoint) or
                    len(entrypoint.encode('utf-8')) > MAX_DETAIL_BYTES):
                raise StatusReportError('invalid status report addon entrypoint')
        error = addon.get('error')
        if error is not None:
            _validate_safe_text(error, MAX_ERROR_BYTES, 'addon error')
        seen.add(identifier)


def _validate_safe_text(value, maximum, field):
    _bounded_text(value, maximum, field)
    lowered = value.lower()
    if any(marker in lowered for marker in _FORBIDDEN_DETAIL_MARKERS):
        raise StatusReportError(f'unsafe status report {field}')


def validate_status_report(report):
    """Validate a report without probing devices or changing client state."""
    if not isinstance(report, Mapping) or set(report) - _ALLOWED_FIELDS:
        raise StatusReportError('invalid status report shape')
    timestamp = report.get('at')
    if not isinstance(timestamp, str) or not _TIMESTAMP_RE.fullmatch(timestamp):
        raise StatusReportError('invalid status report timestamp')
    try:
        datetime.strptime(timestamp, '%Y-%m-%dT%H:%M:%SZ')
    except ValueError as exc:
        raise StatusReportError('invalid status report timestamp') from exc
    _validate_addons(report.get('addons'))
    _validate_capabilities(report.get('capabilities'))
    # Runtime execution is disabled. No service observation may be represented
    # as running, healthy, queued, or otherwise active by this report path.
    if report.get('services') != []:
        raise StatusReportError('client service status reporting is disabled')
    error = report.get('error')
    if error is not None:
        _validate_safe_text(error, MAX_ERROR_BYTES, 'error')
    try:
        encoded = json.dumps(report, separators=(',', ':'), ensure_ascii=False).encode('utf-8')
    except (TypeError, ValueError, UnicodeError) as exc:
        raise StatusReportError('status report is not JSON serializable') from exc
    if len(encoded) > MAX_REPORT_BYTES:
        raise StatusReportError('status report exceeds its bound')

PY_STATUS_REPORT_ADMISSION
chmod +x "$STATUS_REPORT_ADMISSION"

cat > "$ACTOR" <<'PY_ACTOR'
#!/usr/bin/env python3
"""Screentra Cast client command actor.

Reads a pending command file written by the heartbeat agent and executes it
locally on the player device. Actions are mapped to systemctl --user calls
or cache refreshes; results are written to command-result.json for the
heartbeat to surface back to the server.
"""
from __future__ import annotations

import argparse
import datetime
import datetime as _d
import importlib.util
import json
import os
import re
import select
import selectors
import signal
import shutil
import ssl
import stat
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request
from urllib.parse import urlparse
from pathlib import Path


def _load_transcription_request_admission():
    module_path = Path(__file__).with_name(
        'screentra-stt-transcription-request-admission.py'
    )
    spec = importlib.util.spec_from_file_location(
        'screentra_stt_transcription_request_admission', module_path
    )
    if spec is None or spec.loader is None:
        raise RuntimeError('transcription request admission contract is unavailable')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _load_rollback_request_admission():
    module_path = Path(__file__).with_name(
        'screentra-client-service-rollback-request-admission.py'
    )
    spec = importlib.util.spec_from_file_location(
        'screentra_client_service_rollback_request_admission', module_path
    )
    if spec is None or spec.loader is None:
        raise RuntimeError('rollback request admission contract is unavailable')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _load_status_request_admission():
    module_path = Path(__file__).with_name(
        'screentra-client-service-status-request-admission.py'
    )
    spec = importlib.util.spec_from_file_location(
        'screentra_client_service_status_request_admission', module_path
    )
    if spec is None or spec.loader is None:
        raise RuntimeError('status request admission contract is unavailable')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_TRANSCRIPTION_REQUEST_ADMISSION = _load_transcription_request_admission()
_ROLLBACK_REQUEST_ADMISSION = _load_rollback_request_admission()
_STATUS_REQUEST_ADMISSION = _load_status_request_admission()

MAX_PENDING_BYTES = 1 << 20
MAX_JSON_FILE_BYTES = 1 << 20
MAX_SERVER_RESPONSE_BYTES = 1 << 20
MAX_COMMAND_PAYLOAD_BYTES = 64 * 1024
MAX_BLUETOOTH_DEVICES = 128
MAX_AUDIO_SINKS = 128
MAX_CLIENT_ID_BYTES = 200
CLIENT_SERVICE_IDENTIFIER_MAX_BYTES = 128
CLIENT_SERVICE_REQUEST_ID_MAX_BYTES = 128
CLIENT_SERVICE_TRANSCRIBE_ENVELOPE_MAX_BYTES = 512
CLIENT_SERVICE_REASON_MAX_BYTES = 256

ALLOWED_CLIENT_COMMAND_ACTIONS = (
    'restart_renderer', 'restart_kiosk', 'restart_kiosk_display',
    'reload_layout', 'refresh_cache', 'update_client',
    'set_display_count', 'set_touch_binding', 'bluetooth_scan',
    'bluetooth_connect', 'audio_list', 'audio_set_default',
    'audio_set_volume', 'restart_client', 'start_display_preview',
    'stop_display_preview', 'ddc_set', 'display_settings', 'display_power', 'cec_send',
    'ir_send', 'client_service_status', 'client_service_rollback_request',
    'client_service_transcribe_request',
)
_ALLOWED_PENDING_COMMAND_FIELDS = frozenset({
    'client_id', 'action', 'payload', 'requested_at', 'requested_by',
})
MAX_REQUESTED_AT_BYTES = 64
MAX_REQUESTED_BY_BYTES = 128


def _validate_client_service_identifier(value, field):
    if (not isinstance(value, str) or not value or
            len(value.encode('utf-8')) > CLIENT_SERVICE_IDENTIFIER_MAX_BYTES or
            any(not (char.isascii() and (char.isalnum() or char in '._-')) for char in value)):
        raise ValueError(f'{field} is invalid or exceeds its bound')


def validate_client_service_payload(action, payload):
    if action == 'client_service_status':
        _STATUS_REQUEST_ADMISSION.validate_status_request(payload)
        return
    if action == 'client_service_rollback_request':
        _ROLLBACK_REQUEST_ADMISSION.validate_rollback_request(payload)
        return
    if action == 'client_service_transcribe_request':
        _TRANSCRIPTION_REQUEST_ADMISSION.validate_transcription_request(payload)
        return
    if payload is None:
        return
    if not isinstance(payload, dict):
        raise ValueError('client service payload must be a JSON object')
    allowed = ({'service_id', 'activation_id', 'target_version', 'reason'}
               if action == 'client_service_rollback_request' else None)
    if allowed is None:
        return
    if set(payload) - allowed:
        raise ValueError('client service payload contains an unsupported field')
    required = {'service_id', 'activation_id'} if action == 'client_service_rollback_request' else set()
    missing = required - set(payload)
    if missing:
        raise ValueError(f'client service payload is missing {sorted(missing)[0]}')
    for field in ('service_id', 'activation_id', 'target_version'):
        if field in payload:
            _validate_client_service_identifier(payload[field], field)
    if 'reason' in payload:
        reason = payload['reason']
        if (not isinstance(reason, str) or not reason or
                len(reason.encode('utf-8')) > CLIENT_SERVICE_REASON_MAX_BYTES or
                any(ord(char) < 32 or ord(char) == 127 for char in reason)):
            raise ValueError('client service reason is invalid or exceeds its bound')


def validate_pending_command(spec, expected_client_id):
    if not isinstance(spec, dict):
        raise ValueError('pending command must be a JSON object')
    if set(spec) - _ALLOWED_PENDING_COMMAND_FIELDS:
        raise ValueError('pending command contains unsupported fields')
    if (not isinstance(expected_client_id, str) or not expected_client_id or
            len(expected_client_id.encode('utf-8')) > MAX_CLIENT_ID_BYTES):
        raise ValueError('client identity is invalid')
    if spec.get('client_id') != expected_client_id:
        raise ValueError('pending command client identity mismatch')
    if 'requested_at' in spec:
        requested_at = spec['requested_at']
        if (not isinstance(requested_at, str) or not requested_at or
                len(requested_at.encode('utf-8')) > MAX_REQUESTED_AT_BYTES or
                any(ord(char) < 32 or ord(char) == 127 for char in requested_at)):
            raise ValueError('pending command requested_at is invalid')
    if 'requested_by' in spec:
        requested_by = spec['requested_by']
        if requested_by is not None and (
                not isinstance(requested_by, str) or not requested_by or
                len(requested_by.encode('utf-8')) > MAX_REQUESTED_BY_BYTES or
                any(ord(char) < 32 or ord(char) == 127 for char in requested_by)):
            raise ValueError('pending command requested_by is invalid')
    action = spec.get('action')
    if action not in ALLOWED_CLIENT_COMMAND_ACTIONS:
        raise ValueError(f'unsupported client command action: {action}')
    payload = spec.get('payload')
    if payload is not None and not isinstance(payload, dict):
        raise ValueError('client command payload must be a JSON object')
    if payload is not None:
        try:
            encoded = json.dumps(
                payload,
                allow_nan=False,
                separators=(',', ':'),
            ).encode('utf-8')
        except (TypeError, ValueError, UnicodeError) as exc:
            raise ValueError('client command payload is not bounded JSON') from exc
        if len(encoded) > MAX_COMMAND_PAYLOAD_BYTES:
            raise ValueError(f'client command payload exceeds {MAX_COMMAND_PAYLOAD_BYTES} bytes')
        if 'client_id' in payload:
            raise ValueError('client identity is bound to the command envelope')
    if action == 'display_settings':
        if not isinstance(payload, dict):
            raise ValueError('display_settings payload must be a JSON object')
        allowed = {'display_index', 'brightness', 'contrast'}
        if set(payload) - allowed:
            raise ValueError('display_settings payload contains an unsupported field')
        if not isinstance(payload.get('display_index'), int) or isinstance(payload.get('display_index'), bool) or not 0 <= payload['display_index'] <= 3:
            raise ValueError('display_settings display_index must be between 0 and 3')
        supplied = [field for field in ('brightness', 'contrast') if field in payload]
        if not supplied:
            raise ValueError('display_settings requires brightness or contrast')
        for field in supplied:
            value = payload[field]
            if not isinstance(value, int) or isinstance(value, bool) or not 0 <= value <= 100:
                raise ValueError(f'display_settings {field} must be between 0 and 100')
    validate_client_service_payload(action, payload)
    return spec


def _read_bounded_response(response, maximum):
    if isinstance(maximum, bool) or not isinstance(maximum, int) or maximum < 1:
        raise ValueError('response bound is invalid')
    data = response.read(maximum + 1)
    if not isinstance(data, (bytes, bytearray)) or len(data) > maximum:
        raise ValueError('server response exceeds its bound')
    return bytes(data).decode('utf-8')


def _reject_duplicate_json_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('pending command contains duplicate JSON fields')
        result[key] = value
    return result


def _parse_pending_command(text):
    try:
        return json.loads(
            text,
            object_pairs_hook=_reject_duplicate_json_keys,
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError('non-standard JSON constant')),
        )
    except (TypeError, ValueError, UnicodeError) as exc:
        raise ValueError('pending command JSON is invalid') from exc


def _read_bounded_text(path: Path, maximum: int) -> str:
    if isinstance(maximum, bool) or not isinstance(maximum, int) or maximum < 1:
        raise ValueError('file bound is invalid')
    absolute = Path(os.path.abspath(os.fspath(path)))
    current = Path(absolute.anchor)
    for part in absolute.parts[1:]:
        current /= part
        metadata = os.lstat(current)
        if stat.S_ISLNK(metadata.st_mode):
            raise ValueError('file path contains a symlink')
    descriptor = os.open(absolute, os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0))
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > maximum:
            raise ValueError('file is not a bounded regular file')
        raw = os.read(descriptor, maximum + 1)
    finally:
        os.close(descriptor)
    if len(raw) > maximum:
        raise ValueError('file exceeds its bound')
    return raw.decode('utf-8')


def _read_json_file(path: Path, default):
    try:
        return json.loads(
            _read_bounded_text(path, MAX_JSON_FILE_BYTES),
            object_pairs_hook=_reject_duplicate_json_keys,
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError('non-standard JSON constant')),
        )
    except Exception:
        return default


def _server_origin(server: str) -> str:
    parsed = urllib.parse.urlsplit((server or '').strip())
    if parsed.scheme not in ('http', 'https') or not parsed.hostname or parsed.username or parsed.password or parsed.query or parsed.fragment:
        raise ValueError('configured server URL must be an HTTP(S) origin without credentials or query parameters')
    if parsed.scheme == 'http' and parsed.hostname not in {'127.0.0.1', '::1', 'localhost'} and os.environ.get('RIPLEY_ALLOW_INSECURE_HTTP', '').lower() not in ('1', 'true', 'yes'):
        raise ValueError('non-loopback HTTP server URLs require explicit RIPLEY_ALLOW_INSECURE_HTTP=1')
    return urllib.parse.urlunsplit((parsed.scheme, parsed.netloc, parsed.path.rstrip('/'), '', ''))


def _ensure_real_directory(path: Path, create: bool = False) -> bool:
    current = Path(os.path.abspath(os.fspath(path)).split(os.sep)[0] + os.sep)
    absolute = Path(os.path.abspath(os.fspath(path)))
    for part in absolute.parts[1:]:
        current /= part
        try:
            metadata = os.lstat(current)
        except FileNotFoundError:
            if not create:
                return False
            current.mkdir()
            metadata = os.lstat(current)
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
            raise ValueError('client cache directory is not a real directory')
    return True


def _atomic_write_text(path: Path, text: str, mode: int = 0o600) -> None:
    """Replace a cache JSON file atomically without following symlinks."""
    _ensure_real_directory(path.parent, create=True)
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=f'.{path.name}.', suffix='.tmp', dir=str(path.parent)
    )
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, 'w', encoding='utf-8') as handle:
            handle.write(text)
        os.chmod(temporary, mode)
        os.replace(temporary, path)
        temporary = None
    finally:
        if temporary is not None:
            try:
                temporary.unlink()
            except FileNotFoundError:
                pass


MAX_SUBPROCESS_OUTPUT_BYTES = 64 * 1024
MAX_HARDWARE_MESSAGE_BYTES = 512


def _bound_subprocess_output(value: str) -> str:
    encoded = value.encode('utf-8', errors='replace')
    if len(encoded) <= MAX_SUBPROCESS_OUTPUT_BYTES:
        return value
    return encoded[:MAX_SUBPROCESS_OUTPUT_BYTES].decode('utf-8', errors='ignore')


def _bound_hardware_message(value: str) -> str:
    encoded = str(value).encode('utf-8', errors='replace')
    if len(encoded) <= MAX_HARDWARE_MESSAGE_BYTES:
        return str(value)
    return encoded[:MAX_HARDWARE_MESSAGE_BYTES].decode('utf-8', errors='ignore')


def _run_list(args: list[str], timeout: int = 20, input_data: str | None = None, env: dict[str, str] | None = None) -> tuple[int, str, str]:
    process = None
    selector = None
    try:
        process = subprocess.Popen(
            args,
            stdin=subprocess.PIPE if input_data is not None else subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=False,
            env=env,
        )
        if process.stdin is not None:
            process.stdin.write((input_data or '').encode('utf-8'))
            process.stdin.close()
        assert process.stdout is not None and process.stderr is not None
        selector = selectors.DefaultSelector()
        selector.register(process.stdout, selectors.EVENT_READ, 'stdout')
        selector.register(process.stderr, selectors.EVENT_READ, 'stderr')
        buffers = {'stdout': bytearray(), 'stderr': bytearray()}
        deadline = time.monotonic() + timeout
        while selector.get_map():
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise subprocess.TimeoutExpired(args, timeout)
            for key, _ in selector.select(remaining):
                chunk = os.read(key.fileobj.fileno(), MAX_SUBPROCESS_OUTPUT_BYTES + 1)
                if not chunk:
                    selector.unregister(key.fileobj)
                    key.fileobj.close()
                    continue
                buffer = buffers[key.data]
                buffer.extend(chunk)
                if len(buffer) > MAX_SUBPROCESS_OUTPUT_BYTES:
                    raise ValueError('subprocess output exceeds its bound')
        returncode = process.wait(timeout=max(deadline - time.monotonic(), 0.001))
        return (
            returncode,
            bytes(buffers['stdout']).decode('utf-8', errors='replace').strip(),
            bytes(buffers['stderr']).decode('utf-8', errors='replace').strip(),
        )
    except Exception as e:
        if process is not None and process.poll() is None:
            process.kill()
        if process is not None:
            try:
                process.wait(timeout=1)
            except Exception:
                pass
            for stream in (process.stdin, process.stdout, process.stderr):
                if stream is not None:
                    try:
                        stream.close()
                    except Exception:
                        pass
        if selector is not None:
            selector.close()
        return 1, '', _bound_hardware_message(str(e))
    finally:
        if selector is not None:
            selector.close()


def _restart_kiosk(index=0):
    """0.1.13: kiosk restart via the root path unit's request file (NoNewPrivileges-safe), else sudo."""
    try:
        index = int(index)
    except (TypeError, ValueError):
        return 1, '', 'bad display index'
    if not 0 <= index <= 7:
        return 1, '', 'display index out of range'
    control = Path('/run/screentra-cast/control')
    try:
        if control.is_dir() and not control.is_symlink():
            (control / f'restart-kiosk@{index}').write_text('1')
            return 0, 'restart requested', ''
    except OSError:
        pass
    return _run_list(['sudo', '-n', 'systemctl', 'restart', f'screentra-cast-kiosk@{index}.service'])


def ddcutil_detect(bus: str | None = None) -> tuple[bool, str]:
    """Run ddcutil detect to refresh display cache. Returns (ok, message)."""
    bus = _validate_ddc_bus(bus)
    args = ['sudo', '-n', 'ddcutil', 'detect']
    if bus:
        args.extend(['--bus', bus])
    rc, out, err = _run_list(args)
    if rc == 0:
        return True, _bound_hardware_message(out.strip())
    return False, _bound_hardware_message(err.strip() or out.strip())


_DDC_VCP_RE = re.compile(r'^[0-9A-Fa-f]{1,2}$')
_DDC_BUS_RE = re.compile(r'^[1-9][0-9]{0,2}$')


def _validate_ddc_vcp(value: str) -> str:
    if not isinstance(value, str) or _DDC_VCP_RE.fullmatch(value) is None:
        raise ValueError('DDC VCP code is not allowlisted')
    return value


def _validate_ddc_value(value: int) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or not 0 <= value <= 65535:
        raise ValueError('DDC value is outside its bound')
    return value


def _validate_ddc_bus(value: str | None) -> str | None:
    if value is None:
        return None
    if not isinstance(value, str) or _DDC_BUS_RE.fullmatch(value) is None or int(value) > 255:
        raise ValueError('DDC bus is not allowlisted')
    return value


def apply_ddc_control(vcp_code: str, value: int, bus: str | None = None, has_layout: bool = False) -> tuple[bool, str]:
    """Set a bounded DDC/CI VCP value via ddcutil."""
    vcp_code = _validate_ddc_vcp(vcp_code)
    value = _validate_ddc_value(value)
    bus = _validate_ddc_bus(bus)
    if not isinstance(has_layout, bool):
        raise ValueError('DDC layout flag is invalid')
    args = ['sudo', '-n', 'ddcutil', 'setvcp']
    if bus:
        args.extend(['--bus', bus])
    args.extend([vcp_code, str(value)])

    def _do_set():
        rc, out, err = _run_list(args)
        if rc == 0:
            return True, f'DDC: {vcp_code}={value}' + (f' ({_bound_hardware_message(out.strip())})' if out.strip() else '')
        err_msg = err.strip() or out.strip()
        if 'not found' in err_msg.lower() or 'no such file' in err_msg.lower():
            return False, f'ddcutil_not_installed: {_bound_hardware_message(err_msg)}'
        if 'unable to open' in err_msg.lower() or 'i2c' in err_msg.lower() or 'no bus' in err_msg.lower():
            return False, 'ddcutil_no_bus', err_msg
        if 'communication' in err_msg.lower() or 'timeout' in err_msg.lower():
            return False, f'ddcutil_no_support: {_bound_hardware_message(err_msg)}'
        return False, f'DDC failed (rc={rc}): {_bound_hardware_message(err_msg)}'

    ok, msg_or_tag, *extra = _do_set()
    if ok:
        return True, msg_or_tag

    # Retry once if has_layout and display was not found
    if has_layout and msg_or_tag == 'ddcutil_no_bus':
        err_msg = extra[0] if extra else ''
        ddcutil_detect(bus)
        ok2, msg2 = _do_set()
        if ok2:
            return True, f'{msg2} (re-detected)'
        return False, f'{msg_or_tag}: {_bound_hardware_message(err_msg)} — retry after re-detection failed: {_bound_hardware_message(msg2)}'

    return False, msg_or_tag


_CEC_COMMAND_RE = re.compile(r'^(?:pow|standby|is) [0-9A-Fa-f]$')


def _validate_cec_command(cec_cmd: str) -> str:
    if not isinstance(cec_cmd, str) or len(cec_cmd.encode('utf-8')) > 32 or _CEC_COMMAND_RE.fullmatch(cec_cmd) is None:
        raise ValueError('CEC command is not allowlisted')
    return cec_cmd


def apply_cec_command(cec_cmd: str) -> tuple[bool, str]:
    """Send a bounded allowlisted CEC command via cec-client."""
    cec_cmd = _validate_cec_command(cec_cmd)
    rc, out, err = _run_list(
        ['sudo', '-n', 'cec-client', '-d', '1', '-s'],
        input_data=f'{cec_cmd}\n',
    )
    if rc == 0:
        return True, f'CEC: {cec_cmd}' + (f' — {_bound_hardware_message(out.strip())}' if out.strip() else '')
    return False, f'CEC failed (rc={rc}): {_bound_hardware_message(err.strip() or out.strip())}'


def _bluetoothctl_devices(text: str) -> list[dict]:
    devices = []
    seen = set()
    for line in (text or '').splitlines():
        match = re.match(r'^\s*Device\s+([0-9A-Fa-f:]{17})\s*(.*)$', line)
        if not match:
            continue
        address = match.group(1).upper()
        if address in seen:
            continue
        seen.add(address)
        try:
            name = _validate_bluetooth_name(match.group(2).strip())
        except ValueError:
            name = address
        devices.append({'address': address, 'name': name or address})
        if len(devices) >= MAX_BLUETOOTH_DEVICES:
            break
    return devices


def _validate_bluetooth_name(value: str) -> str:
    if not isinstance(value, str) or not value or len(value.encode('utf-8')) > 128 or any(ord(char) < 32 or ord(char) == 127 for char in value):
        raise ValueError('Bluetooth device name is invalid')
    return value.strip()


def _bounded_integer_input(value, minimum: int, maximum: int, label: str) -> int:
    if isinstance(value, bool):
        raise ValueError(f'{label} must be an integer')
    if isinstance(value, int):
        parsed = value
    elif isinstance(value, str) and re.fullmatch(r'[0-9]+', value):
        parsed = int(value)
    else:
        raise ValueError(f'{label} must be an integer')
    return max(minimum, min(parsed, maximum))


def _validate_display_index(value) -> int:
    if isinstance(value, bool):
        raise ValueError('display index is invalid')
    if isinstance(value, int):
        index = value
    elif isinstance(value, str) and re.fullmatch(r'[0-9]+', value):
        index = int(value)
    else:
        raise ValueError('display index is invalid')
    if not 0 <= index <= 3:
        raise ValueError('display index is outside the supported range')
    return index


def _validate_optional_bool(value, label: str) -> bool:
    if not isinstance(value, bool):
        raise ValueError(f'{label} must be boolean')
    return value


def bluetooth_scan(payload: dict | None) -> tuple[bool, str, dict]:
    payload = payload or {}
    if not isinstance(payload, dict):
        return False, 'Bluetooth scan payload must be an object', {}
    try:
        duration = _bounded_integer_input(payload.get('duration_seconds', 10), 5, 30, 'duration')
    except ValueError:
        return False, 'Bluetooth scan duration must be a number from 5 to 30 seconds', {}
    if shutil.which('bluetoothctl') is None:
        return False, 'bluetoothctl is not installed on this client', {'devices': []}
    _run_list(['bluetoothctl', 'power', 'on'], timeout=10)
    rc, out, err = _run_list(['bluetoothctl', '--timeout', str(duration), 'scan', 'on'], timeout=duration + 10)
    _, listed, list_err = _run_list(['bluetoothctl', 'devices'], timeout=10)
    devices = _bluetoothctl_devices(listed or out)
    if not devices and rc != 0:
        return False, f'Bluetooth scan failed: {_bound_hardware_message(err or out or list_err or "unknown error")}', {'devices': []}
    return True, f'Bluetooth scan found {len(devices)} device(s)', {'devices': devices, 'duration_seconds': duration}


def _find_bluetooth_sink(address: str, name: str | None) -> str | None:
    if shutil.which('wpctl') is None:
        return None
    _, output, _ = _run_list(['wpctl', 'status'], timeout=10)
    address_key = re.sub(r'[^0-9a-f]', '', address.lower())
    name_key = (name or '').strip().lower()
    for line in (output or '').splitlines():
        if not re.search(r'bluez_(?:output|sink)', line, re.IGNORECASE):
            continue
        normalized = re.sub(r'[^0-9a-f]', '', line.lower())
        if address_key and address_key not in normalized and name_key not in line.lower():
            continue
        match = re.match(r'^\s*[│*]*\s*(\d+)\.\s+', line)
        if match:
            return match.group(1)
    return None


def bluetooth_connect(payload: dict | None) -> tuple[bool, str, dict]:
    payload = payload or {}
    if not isinstance(payload, dict):
        return False, 'Bluetooth connect payload must be an object', {}
    raw_address = payload.get('address')
    raw_name = payload.get('name')
    if not isinstance(raw_address, str) or (raw_name is not None and not isinstance(raw_name, str)):
        return False, 'Bluetooth address and name must be strings', {}
    address = raw_address.strip().upper()
    raw_name = raw_name.strip() if raw_name is not None else ''
    try:
        name = _validate_bluetooth_name(raw_name) if raw_name else address
    except ValueError:
        return False, 'Bluetooth device name is invalid', {}
    if not re.fullmatch(r'[0-9A-F]{2}(?::[0-9A-F]{2}){5}', address):
        return False, 'A valid Bluetooth device address is required', {}
    if shutil.which('bluetoothctl') is None:
        return False, 'bluetoothctl is not installed on this client', {}
    _run_list(['bluetoothctl', 'power', 'on'], timeout=10)
    rc, out, err = _run_list(['bluetoothctl', 'connect', address], timeout=30)
    text = '\n'.join(v for v in (out, err) if v)
    message_text = _bound_hardware_message(text)
    connected = rc == 0 and not re.search(r'failed|not available|error', text, re.IGNORECASE)
    details = {'address': address, 'name': name, 'connected': connected, 'bluetooth_output': _bound_hardware_message(text[-1200:])}
    if not connected:
        return False, f'Bluetooth connection failed: {message_text or f"exit code {rc}"}', details
    time.sleep(1)
    sink_id = _find_bluetooth_sink(address, name)
    if sink_id and shutil.which('wpctl'):
        sink_rc, sink_out, sink_err = _run_list(['wpctl', 'set-default', sink_id], timeout=10)
        details['audio_sink_id'] = sink_id
        details['audio_device_selected'] = sink_rc == 0
        if sink_rc == 0:
            return True, f'Connected to {name}; Bluetooth audio output selected', details
        details['audio_selection_error'] = _bound_hardware_message(sink_err or sink_out)
    else:
        details['audio_device_selected'] = False
        details['audio_selection_error'] = 'Bluetooth connected, but no PipeWire Bluetooth audio sink was found yet'
    return True, f'Connected to {name}; audio output selection may require a short PipeWire delay', details


def _wpctl_sinks(text: str) -> list[dict]:
    sinks = []
    in_sinks = False
    for line in (text or '').splitlines():
        stripped = line.strip()
        if re.search(r'\b(?:Audio )?Sinks:', stripped, re.IGNORECASE):
            in_sinks = True
            continue
        if in_sinks and re.search(r'\b(?:Devices|Sources|Filters|Streams|Audio Sources):', stripped, re.IGNORECASE):
            break
        if not in_sinks:
            continue
        match = re.search(r'(?<!\d)(\d+)\.\s+(.+?)\s*$', line)
        if not match:
            continue
        sink_id = match.group(1)
        if len(sink_id) > 8:
            continue
        name = re.sub(r'^\*\s*', '', match.group(2)).strip()
        name = re.sub(r'\s+\[vol:.*?\]\s*$', '', name).strip()
        name = _validate_audio_device_name(name)
        if not any(item['id'] == sink_id for item in sinks):
            sinks.append({'id': sink_id, 'name': name, 'default': '*' in line[:match.start(2)]})
            if len(sinks) >= MAX_AUDIO_SINKS:
                break
    return sinks


def _validate_audio_device_name(value: str) -> str:
    if not isinstance(value, str) or len(value.encode('utf-8')) > 128 or any(ord(char) < 32 or ord(char) == 127 for char in value):
        return 'unnamed audio device'
    return value.strip() or 'unnamed audio device'


def audio_list() -> tuple[bool, str, dict]:
    if shutil.which('wpctl') is None:
        return False, 'wpctl is not installed on this client', {'devices': []}
    rc, out, err = _run_list(['wpctl', 'status'], timeout=10)
    devices = _wpctl_sinks(out)
    if rc != 0:
        return False, f'Audio device scan failed: {_bound_hardware_message(err or out or f"exit code {rc}")}', {'devices': devices}
    return True, f'Found {len(devices)} audio output device(s)', {'devices': devices}


def _validate_audio_sink_id(value: str) -> str:
    if not isinstance(value, str) or value == '@DEFAULT_AUDIO_SINK@':
        if value == '@DEFAULT_AUDIO_SINK@':
            return value
        raise ValueError('audio sink identifier is invalid')
    if not re.fullmatch(r'[0-9]{1,8}', value):
        raise ValueError('audio sink identifier is invalid')
    return value


def audio_set_default(payload: dict | None) -> tuple[bool, str, dict]:
    payload = payload or {}
    if not isinstance(payload, dict):
        return False, 'Audio payload must be an object', {}
    raw_sink_id = payload.get('sink_id')
    if not isinstance(raw_sink_id, str):
        return False, 'A valid audio output device is required', {}
    try:
        sink_id = _validate_audio_sink_id(raw_sink_id.strip())
    except ValueError:
        return False, 'A valid audio output device is required', {}
    if shutil.which('wpctl') is None:
        return False, 'wpctl is not installed on this client', {}
    rc, out, err = _run_list(['wpctl', 'set-default', sink_id], timeout=10)
    if rc == 0:
        return True, f'Audio output selected: {sink_id}', {'sink_id': sink_id}
    return False, f'Audio output selection failed: {_bound_hardware_message(err or out or f"exit code {rc}")}', {'sink_id': sink_id}


def audio_set_volume(payload: dict | None) -> tuple[bool, str, dict]:
    payload = payload or {}
    if not isinstance(payload, dict):
        return False, 'Audio payload must be an object', {}
    raw_sink_id = payload.get('sink_id', '@DEFAULT_AUDIO_SINK@')
    raw_value = payload.get('value')
    if not isinstance(raw_sink_id, str):
        return False, 'Volume must be a number from 0 to 100', {}
    try:
        sink_id = _validate_audio_sink_id(raw_sink_id.strip())
        value = _bounded_integer_input(raw_value, 0, 100, 'volume')
    except (TypeError, ValueError):
        return False, 'Volume must be a number from 0 to 100', {}
    if not sink_id.isdigit() and sink_id != '@DEFAULT_AUDIO_SINK@':
        return False, 'A valid audio output device is required', {}
    if shutil.which('wpctl') is None:
        return False, 'wpctl is not installed on this client', {}
    rc, out, err = _run_list(['wpctl', 'set-volume', sink_id, f'{value}%'], timeout=10)
    if rc == 0:
        return True, f'Client audio volume set to {value}%', {'sink_id': sink_id, 'volume': value}
    return False, f'Client audio volume failed: {_bound_hardware_message(err or out or f"exit code {rc}")}', {'sink_id': sink_id, 'volume': value}


def restart_client() -> tuple[bool, str, dict]:
    if shutil.which('systemctl') is None:
        return False, 'systemctl is not available on this client', {}
    rc, out, err = _run_list(['sudo', '-n', 'systemctl', 'reboot'], timeout=20)
    if rc == 0:
        return True, 'Client reboot requested', {'reboot_requested': True}
    return False, f'Client reboot failed: {_bound_hardware_message(err or out or f"exit code {rc}")}', {'reboot_requested': False}


def has_systemctl_user() -> bool:
    if shutil.which("systemctl") is None:
        return False
    rc, _, _ = _run_list(["systemctl", "--user", "status"])
    return rc == 0


def systemctl_user(action: str, unit: str) -> tuple[bool, str]:
    rc, out, err = _run_list(["systemctl", "--user", action, unit])
    ok = rc == 0
    return ok, _bound_hardware_message((out or err or f"{action} {unit} rc={rc}").strip())


def restart_system_kiosk() -> tuple[bool, str]:
    """Restart the system kiosk wrapper used by the deployed player.

    Some installations run the renderer and Chromium as children of the
    system-level kiosk service rather than under a persistent systemd --user
    manager. In that layout there is no user D-Bus session for the actor, so
    the user-unit path cannot work. Restarting the kiosk wrapper is the
    supported fallback and brings the renderer/browser pair back together.
    """
    rc, out, err = _restart_kiosk(0)
    return rc == 0, _bound_hardware_message((out or err or f'restart screentra-cast-kiosk@0.service rc={rc}').strip())


def apply_display_count(cache_dir: Path, max_displays) -> tuple[bool, str, dict]:
    """Persist active display count and apply renderer/browser services.

    One labwc compositor owns DRM (system screentra-cast-kiosk@0). Secondary
    displays are Chromium windows attached to wayland-0 via user
    screentra-kiosk-browser@N services; never start extra system labwc seats on a
    single-GPU player.
    """
    install_dir = cache_dir.parent
    config_path = install_dir / 'config.json'
    try:
        cfg = _read_json_file(config_path, {})
    except Exception:
        cfg = {}
    if not isinstance(cfg, dict):
        cfg = {}
    try:
        raw_installer = cfg.get('installer_detected_max_displays', 1)
        installer = _bounded_integer_input(raw_installer, 1, 4, 'display count')
    except ValueError:
        installer = 1
    if max_displays is None:
        override = None
        active = installer
    else:
        try:
            override = _bounded_integer_input(max_displays, 1, min(installer, 4), 'display count')
        except ValueError:
            return False, 'display count must be numeric', {}
        active = override
    cfg['installer_detected_max_displays'] = installer
    cfg['max_displays'] = override
    cfg.setdefault('last_detected_displays', [])
    _ensure_real_directory(config_path.parent, create=True)
    _atomic_write_text(config_path, json.dumps(cfg, indent=2))

    details = {'config_path': str(config_path), 'installer_detected_max_displays': installer, 'max_displays': override, 'active_max_displays': active, 'steps': []}
    if has_systemctl_user():
        _run_list(['systemctl', '--user', 'daemon-reload'])
        for i in range(4):
            if i < active:
                ok1, msg1 = systemctl_user('enable', f'screentra-client-renderer@{i}.service')
                ok2, msg2 = systemctl_user('restart', f'screentra-client-renderer@{i}.service')
                details['steps'].append({'unit': f'screentra-client-renderer@{i}.service', 'enable': ok1, 'restart': ok2, 'message': msg2 or msg1})
                if i > 0:
                    ok3, msg3 = systemctl_user('enable', f'screentra-kiosk-browser@{i}.service')
                    ok4, msg4 = systemctl_user('restart', f'screentra-kiosk-browser@{i}.service')
                    details['steps'].append({'unit': f'screentra-kiosk-browser@{i}.service', 'enable': ok3, 'restart': ok4, 'message': msg4 or msg3})
            else:
                ok1, msg1 = systemctl_user('stop', f'screentra-client-renderer@{i}.service')
                ok2, msg2 = systemctl_user('disable', f'screentra-client-renderer@{i}.service')
                ok3, msg3 = systemctl_user('stop', f'screentra-kiosk-browser@{i}.service')
                ok4, msg4 = systemctl_user('disable', f'screentra-kiosk-browser@{i}.service')
                details['steps'].append({'unit': f'display-{i}', 'disabled': True, 'messages': [msg1,msg2,msg3,msg4]})
    # Prevent accidental second DRM-master labwc seats; display 1+ attach to wayland-0.
    for i in range(1,4):
        _run_list(['sudo', '-n', 'systemctl', 'disable', '--now', f'screentra-cast-kiosk@{i}.service'])
        details['steps'].append({'unit': f'screentra-cast-kiosk@{i}.service', 'disabled_system_seat': True})

    # Apply compositor output policy live when wayland-0 is available. Do not
    # restart labwc just to change display count; restarting can briefly drop DRM
    # and leave stale Chromium/orphan labwc processes. Boot-time policy remains in
    # screentra-kiosk.sh for reboots.
    try:
        env = os.environ.copy()
        env.setdefault('XDG_RUNTIME_DIR', f'/run/user/{os.getuid()}')
        env.setdefault('WAYLAND_DISPLAY', 'wayland-0')
        out = _bounded_check_output(['wlr-randr', '--json'], MAX_WLR_JSON_BYTES, 3, env=env)
        data = json.loads(
            out,
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError('non-standard JSON constant')),
        )
        if not isinstance(data, list):
            raise ValueError('wlr-randr output is not a list')
        outputs = [o for o in data[:MAX_WLR_OUTPUTS] if isinstance(o, dict) and o.get('name')]
        outputs.sort(key=lambda o: o.get('name',''))
        x = 0
        for idx, o in enumerate(outputs):
            name = o.get('name')
            try:
                name = _validate_display_connector(name)
            except ValueError:
                continue
            cur = next((m for m in o.get('modes', []) if m.get('current')), None)
            pref = next((m for m in o.get('modes', []) if m.get('preferred')), None)
            mode = cur or pref or {}
            width = int(mode.get('width') or 0)
            if idx < active:
                rc, _, err = _run_list(
                    ['wlr-randr', '--output', name, '--on', '--pos', f'{x},0'],
                    timeout=5,
                    env=env,
                )
                details['steps'].append({'output': name, 'action': 'on', 'x': x, 'code': rc, 'stderr': _bound_hardware_message(err)})
                x += width
            elif o.get('enabled'):
                rc, _, err = _run_list(
                    ['wlr-randr', '--output', name, '--off'],
                    timeout=5,
                    env=env,
                )
                details['steps'].append({'output': name, 'action': 'off', 'code': rc, 'stderr': _bound_hardware_message(err)})
    except Exception as e:
        details['steps'].append({'output_policy': 'skipped', 'error': _bound_hardware_message(str(e))})
        rc,out,err = _restart_kiosk(0)
        details['steps'].append({'unit': 'screentra-cast-kiosk@0.service', 'restart_code': rc, 'message': _bound_hardware_message(out or err)})

    ok = has_systemctl_user()
    return ok, f'active display count set to {active}', details


_TOUCH_DEVICE_RE = re.compile(r'^/dev/[A-Za-z0-9._:+@/-]{1,240}$')


def _validate_touch_device_path(value: str | None) -> str | None:
    if value is None or value == '':
        return None
    if not isinstance(value, str) or '..' in value or _TOUCH_DEVICE_RE.fullmatch(value) is None:
        raise ValueError('touch device path is not allowlisted')
    return value


def _validate_touch_device_name(value: str | None) -> str | None:
    if value is None or value == '':
        return None
    if not isinstance(value, str) or len(value.encode('utf-8')) > 128 or any(ord(char) < 32 or ord(char) == 127 for char in value):
        raise ValueError('touch device name is not bounded')
    return value.strip() or None


def _validate_actor_label(value: str | None, field: str) -> str | None:
    if value is None or value == '':
        return None
    if not isinstance(value, str) or len(value.encode('utf-8')) > 128 or any(ord(char) < 32 or ord(char) == 127 for char in value):
        raise ValueError(f'{field} is not bounded')
    return value.strip() or None


def _resolve_touch_name(device_path: str | None, device_name: str | None = None) -> str | None:
    if device_name:
        return _validate_touch_device_name(device_name)
    if not device_path:
        return None
    try:
        blocks = _read_bounded_text(Path('/proc/bus/input/devices'), 256 * 1024).split('\n\n')
        target = Path(device_path).name
        for block in blocks:
            if target not in block:
                continue
            for line in block.splitlines():
                if line.startswith('N:') and 'Name=' in line:
                    return _validate_touch_device_name(line.split('Name=', 1)[1].strip().strip('"'))
    except Exception:
        pass
    return None


_DISPLAY_CONNECTOR_RE = re.compile(r'^[A-Za-z0-9_.:-]{1,128}$')


def _validate_display_connector(value: str) -> str:
    if not isinstance(value, str) or len(value.encode('utf-8')) > 128 or _DISPLAY_CONNECTOR_RE.fullmatch(value) is None:
        raise ValueError('display connector is not allowlisted')
    return value


def _display_connectors_for_indexes(config: dict, indexes: list[int]) -> list[str]:
    displays = config.get('last_detected_displays') or []
    out = []
    for idx in indexes:
        for d in displays:
            try:
                if int(d.get('display_index', -1)) == int(idx):
                    c = d.get('connector') or d.get('label')
                    try:
                        c = _validate_display_connector(c)
                    except ValueError:
                        continue
                    if c not in out:
                        out.append(c)
                    break
            except Exception:
                continue
    return out


def apply_touch_binding(cache_dir: Path, payload: dict) -> tuple[bool, str, dict]:
    install_dir = cache_dir.parent
    config_path = install_dir / 'config.json'
    try:
        cfg = _read_json_file(config_path, {})
    except Exception:
        cfg = {}
    if not isinstance(cfg, dict):
        cfg = {}
    dev_path = _validate_touch_device_path(payload.get('device_path') or payload.get('path'))
    dev_name = _resolve_touch_name(dev_path, payload.get('device_name'))
    requested_by = _validate_actor_label(payload.get('requested_by'), 'touch binding requester')
    allow_joined = payload.get('allow_joined_displays', False)
    if not isinstance(allow_joined, bool):
        raise ValueError('joined display flag is invalid')
    raw_indexes = payload.get('target_display_indexes') or payload.get('display_indexes') or payload.get('display_index') or [0]
    if not isinstance(raw_indexes, list):
        raw_indexes = [raw_indexes]
    indexes = []
    for v in raw_indexes:
        try:
            if isinstance(v, bool):
                raise ValueError
            i = max(0, min(int(v), 3))
            if i not in indexes:
                indexes.append(i)
        except Exception:
            pass
    if not indexes:
        indexes = [0]
    indexes = indexes[:2] if allow_joined else indexes[:1]
    binding = {
        'device_path': dev_path,
        'device_name': dev_name,
        'target_display_indexes': indexes,
        'target_connectors': _display_connectors_for_indexes(cfg, indexes),
        'allow_joined_displays': allow_joined,
        'updated_at': datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None).isoformat() + 'Z',
        'updated_by': requested_by or 'actor',
    }
    cfg['touch_binding'] = binding
    _ensure_real_directory(config_path.parent, create=True)
    _atomic_write_text(config_path, json.dumps(cfg, indent=2))
    if dev_path:
        _ensure_real_directory(cache_dir, create=True)
        _atomic_write_text(Path(cache_dir, 'touch-device.json'), json.dumps({'path': dev_path, 'name': dev_name}, indent=2))
    details = {'config_path': str(config_path), 'touch_binding': binding, 'steps': []}
    # Restart labwc so rc.xml <touch> mapping is reloaded, then let browser services return.
    rc, out, err = _restart_kiosk(0)
    details['steps'].append({'unit': 'screentra-cast-kiosk@0.service', 'restart_code': rc, 'message': _bound_hardware_message(out or err)})
    if has_systemctl_user():
        systemctl_user('restart', 'screentra-client-heartbeat.service')
        for i in range(4):
            systemctl_user('try-restart', f'screentra-client-renderer@{i}.service')
            systemctl_user('try-restart', f'screentra-kiosk-browser@{i}.service')
    ok = rc == 0 or has_systemctl_user()
    return ok, 'touch binding applied; labwc/browser services restarted', details


def tls_context(cache_dir: Path | None = None):
    """Use the Screentra Cast CA bundle directly when present, independent of OS trust."""
    candidates = []
    if os.environ.get('RIPLEY_CA_CERT'):
        candidates.append(Path(os.environ['RIPLEY_CA_CERT']))
    if cache_dir is not None:
        candidates.append(cache_dir.parent / 'screentra-cast-signage-ca.crt')
    candidates.append(Path.home() / '.local/share/ripley-player-client/screentra-cast-signage-ca.crt')
    for cafile in candidates:
        if cafile.exists():
            try:
                ca_data = _read_bounded_text(cafile, 256 * 1024)
                return ssl.create_default_context(cadata=ca_data)
            except Exception as e:
                print(f'warning: failed to load Screentra Cast CA {cafile}: {e}', flush=True)
    raise RuntimeError('Screentra Cast CA certificate is unavailable or invalid')


def validate_server_url(server: str):
    parsed = urlparse((server or '').strip())
    if parsed.scheme not in ('https', 'http') or not parsed.hostname:
        raise ValueError('server URL must include an https:// origin')
    if parsed.scheme == 'http' and parsed.hostname not in ('127.0.0.1', 'localhost', '::1'):
        raise ValueError('non-loopback server URLs must use HTTPS')
    return parsed

def urlopen_ripley(req, timeout=10, cache_dir: Path | None = None):
    kw = {'timeout': timeout}
    parsed = validate_server_url(req.full_url)
    if parsed.scheme == 'https':
        ctx = tls_context(cache_dir)
        kw['context'] = ctx
    return urllib.request.urlopen(req, **kw)


def _preview_pid_path(cache_dir: Path, display_index: int) -> Path:
    return cache_dir / f'display-preview-{display_index}.pid'


def _preview_state_path(cache_dir: Path, display_index: int) -> Path:
    return cache_dir / f'display-preview-{display_index}.json'


def _preview_token(cache_dir: Path) -> str:
    token_path = cache_dir.parent / 'client-auth-token'
    try:
        token = _read_bounded_text(token_path, 4096).strip()
    except Exception:
        return ''
    return token


def _write_preview_state(cache_dir: Path, display_index: int, state: dict) -> None:
    _atomic_write_text(_preview_state_path(cache_dir, display_index), json.dumps(state, indent=2))


def _preview_connector(cache_dir: Path, display_index: int) -> str | None:
    data = _read_json_file(cache_dir / f'display-{display_index}.json', {})
    connector = data.get('connector')
    try:
        return _validate_display_connector(connector) if connector else None
    except ValueError:
        return None


def _discover_sway_socket(runtime: str, env: dict[str, str]) -> str | None:
    """Return a live Sway IPC socket, ignoring stale sockets in the runtime dir."""
    if not shutil.which('swaymsg'):
        return None
    candidates = []
    configured = env.get('SWAYSOCK')
    if configured:
        candidates.append(Path(configured))
    try:
        discovered = sorted(
            (p for p in Path(runtime).glob('sway-ipc.*.sock') if p.is_socket()),
            key=lambda p: p.stat().st_mtime_ns,
            reverse=True,
        )
    except OSError:
        discovered = []
    candidates.extend(path for path in discovered if path not in candidates)
    for socket_path in candidates[:8]:
        rc, _, _ = _run_list(
            ['swaymsg', '-s', str(socket_path), '-t', 'get_version'],
            timeout=3,
            env=env,
        )
        if rc == 0:
            return str(socket_path)
    return None


def _preview_wayland_env() -> dict[str, str]:
    """Provide Wayland runtime variables when the actor is a system service."""
    env = os.environ.copy()
    runtime = env.get('XDG_RUNTIME_DIR')
    if not runtime:
        for candidate in ('/run/board', f"/run/user/{os.getuid()}"):
            if Path(candidate).is_dir():
                runtime = candidate
                env['XDG_RUNTIME_DIR'] = candidate
                break
    if runtime and not env.get('WAYLAND_DISPLAY'):
        sockets = sorted(
            p for p in Path(runtime).glob('wayland-*')
            if p.is_socket()
        )
        if sockets:
            env['WAYLAND_DISPLAY'] = sockets[0].name
    if runtime and not env.get('SWAYSOCK'):
        sway_socket = _discover_sway_socket(runtime, env)
        if sway_socket:
            env['SWAYSOCK'] = sway_socket
    return env


def _display_renderer_units(display_index: int) -> list[tuple[str, str]]:
    if display_index == 0:
        return [('system', 'screentra-cast-kiosk@0.service')]
    return [
        ('user', f'screentra-client-renderer@{display_index}.service'),
        ('user', f'screentra-kiosk-browser@{display_index}.service'),
    ]


def display_renderer_active(display_index: int) -> bool:
    """Return whether the display-specific renderer/browser is active."""
    units = _display_renderer_units(display_index)
    for scope, unit_name in units:
        if scope == 'system':
            rc, _, _ = _run_list(
                ['sudo', '-n', 'systemctl', 'is-active', '--quiet', unit_name],
                timeout=10,
            )
            if rc != 0:
                return False
        elif not systemctl_user('is-active', unit_name)[0]:
            return False
    return True


def _system_display_renderer_action(action: str, unit_name: str) -> tuple[bool, str]:
    rc, out, err = _run_list(
        ['sudo', '-n', 'systemctl', action, unit_name],
        timeout=30,
    )
    return rc == 0, _bound_hardware_message((out or err or f'{action} {unit_name} rc={rc}').strip())


def stop_display_renderer(display_index: int) -> tuple[bool, str]:
    """Stop rendering for one display while leaving the control plane alive."""
    units = list(reversed(_display_renderer_units(display_index)))
    messages = []
    for scope, unit_name in units:
        if scope == 'system':
            ok, message = _system_display_renderer_action('stop', unit_name)
        else:
            ok, message = systemctl_user('stop', unit_name)
        messages.append(message)
        if not ok:
            return False, _bound_hardware_message('; '.join(messages))
    return True, _bound_hardware_message('; '.join(messages))


def suspend_primary_display_renderer(env: dict[str, str]) -> tuple[bool, str]:
    """Stop display 0's browser/renderer without stopping its compositor.

    The primary system kiosk unit owns Sway as well as the browser and
    renderer. Stopping that unit destroys the compositor and therefore loses
    the DPMS state. Close only the display-0 Chromium surface and terminate
    only the display-0 renderer process; leave the unit/Sway alive so the
    compositor can keep the output powered off and receive the later wake
    command.
    """
    socket = env.get('SWAYSOCK')
    if not socket:
        return False, 'active Sway compositor socket is unavailable'
    messages = []
    rc, out, err = _run_list(
        [
            'swaymsg', '-s', socket,
            '[app_id="screentra-cast-display-0"] kill',
        ],
        timeout=10,
        env=env,
    )
    if rc == 0:
        messages.append('display-0 browser surface closed')
    elif 'No matching node' in (out or err):
        messages.append('display-0 browser surface was already closed')
    else:
        return False, _bound_hardware_message(
            out or err or 'failed to close display-0 browser surface'
        )

    def _terminate_matching(pattern: str, label: str) -> tuple[bool, int, str]:
        rc, output, error = _run_list(
            ['pgrep', '-u', str(os.getuid()), '-f', pattern],
            timeout=5,
        )
        if rc not in {0, 1}:
            return False, 0, _bound_hardware_message(
                error or output or f'failed to find {label} (rc={rc})'
            )
        pids = []
        for raw_pid in (output or '').splitlines()[:16]:
            try:
                pid = int(raw_pid.strip())
            except ValueError:
                continue
            if 1 <= pid <= 4194304 and pid != os.getpid():
                pids.append(pid)
        for pid in pids:
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                continue
            except OSError as exc:
                return False, len(pids), _bound_hardware_message(
                    f'failed to stop {label} pid {pid}: {exc}'
                )
        return True, len(pids), ''

    browser_ok, browser_count, browser_message = _terminate_matching(
        r'chromium.*screentra-cast-display-0', 'display-0 browser'
    )
    if not browser_ok:
        return False, browser_message
    messages.append(f'display-0 browser process stopped ({browser_count})')

    renderer_ok, renderer_count, renderer_message = _terminate_matching(
        r'screentra-client-renderer\.py.*--port 3900', 'display-0 renderer'
    )
    if not renderer_ok:
        return False, renderer_message
    messages.append(f'display-0 renderer stopped ({renderer_count})')
    return True, _bound_hardware_message('; '.join(messages))


def start_display_renderer(display_index: int) -> tuple[bool, str]:
    """Start rendering for one display after a power-on transition."""
    messages = []
    for scope, unit_name in _display_renderer_units(display_index):
        if scope == 'system':
            ok, message = _system_display_renderer_action('start', unit_name)
        else:
            ok, message = systemctl_user('start', unit_name)
        messages.append(message)
        if not ok:
            return False, _bound_hardware_message('; '.join(messages))
    return True, _bound_hardware_message('; '.join(messages))


def restart_display_renderer(display_index: int) -> tuple[bool, str]:
    """Refresh one display's rendering after an in-place power transition."""
    if display_index == 0:
        return restart_system_kiosk()
    return systemctl_user('restart', f'screentra-kiosk-browser@{display_index}.service')


def refresh_or_start_display_renderer(display_index: int) -> tuple[bool, str, str]:
    """Refresh an active renderer or start one that was suspended."""
    if display_renderer_active(display_index):
        ok, message = restart_display_renderer(display_index)
        return ok, message, 'restarted'
    ok, message = start_display_renderer(display_index)
    return ok, message, 'started'


def apply_display_power(cache_dir: Path, display_index: int | None, state: str) -> tuple[bool, str, dict]:
    """Apply Linux DPMS/KMS power state and suspend/resume display rendering."""
    if display_index is None or display_index < 0 or display_index > 3:
        return False, 'a display index from 0 to 3 is required', {}
    if not isinstance(state, str) or state not in {'on', 'off'}:
        return False, 'display power state must be on or off', {}
    connector = _preview_connector(cache_dir, display_index)
    if not connector:
        return False, f'no connector is recorded for display {display_index}', {'display_index': display_index}
    # If the primary stack is not running there is no compositor IPC to wake;
    # start the complete stack first. During a normal suspend, the system kiosk
    # unit remains active and only its browser/renderer are stopped below.
    initial_env = _preview_wayland_env()
    if state == 'on' and (
        (display_index == 0 and not initial_env.get('SWAYSOCK'))
        or (display_index != 0 and not display_renderer_active(display_index))
    ):
        renderer_ok, renderer_message = start_display_renderer(display_index)
        details = {
            'display_index': display_index,
            'connector': connector,
            'state': state,
            'method': 'kiosk-stack-start',
            'renderer_started': renderer_ok,
            'renderer_start_message': renderer_message,
        }
        if not renderer_ok:
            return False, _bound_hardware_message(f'display renderer start failed: {renderer_message}'), details
        return True, _bound_hardware_message(f'display renderer started: {renderer_message}'), details

    env = initial_env
    if state == 'off' and display_index == 0:
        if not env.get('SWAYSOCK') or not shutil.which('swaymsg'):
            return False, 'active Sway compositor is required for Linux DPMS suspend', {
                'display_index': display_index,
                'connector': connector,
                'state': state,
                'method': 'sway-dpms',
                'stage': 'discover-compositor',
            }
        renderer_ok, renderer_message = suspend_primary_display_renderer(env)
        details = {
            'display_index': display_index,
            'connector': connector,
            'state': state,
            'method': 'sway-dpms',
            'renderer_suspended': renderer_ok,
            'renderer_suspend_message': renderer_message,
        }
        if not renderer_ok:
            return False, _bound_hardware_message(
                f'display renderer suspend failed: {renderer_message}'
            ), details
        rc, out, err = _run_list(
            ['swaymsg', '-s', env['SWAYSOCK'], 'output', connector, 'power', 'off'],
            timeout=10,
            env=env,
        )
        message = _bound_hardware_message(
            out or err or ('display powered off via Sway DPMS' if rc == 0 else 'Sway DPMS suspend failed')
        )
        details['return_code'] = rc
        if rc != 0:
            return False, message, details
        return True, _bound_hardware_message(f'{message}; renderer suspended'), details

    requested = '--on' if state == 'on' else '--off'
    if state == 'on' and env.get('SWAYSOCK') and shutil.which('swaymsg'):
        enable_rc, enable_out, enable_err = _run_list(
            ['wlr-randr', '--output', connector, '--on'],
            timeout=10,
            env=env,
        )
        if enable_rc != 0:
            message = _bound_hardware_message(
                enable_out or enable_err or 'failed to re-enable output before Sway DPMS wake'
            )
            return False, message, {
                'display_index': display_index,
                'connector': connector,
                'state': state,
                'method': 'wlr-randr+sway-dpms',
                'stage': 'enable-output',
                'enable_return_code': enable_rc,
            }
        rc, out, err = _run_list(
            ['swaymsg', '-s', env['SWAYSOCK'], 'output', connector, 'power', 'on'],
            timeout=10,
            env=env,
        )
        message = _bound_hardware_message(
            out or err or ('display powered on via Sway DPMS' if rc == 0 else 'Sway DPMS wake failed')
        )
        details = {
            'display_index': display_index,
            'connector': connector,
            'state': state,
            'method': 'wlr-randr+sway-dpms',
            'enable_return_code': enable_rc,
            'return_code': rc,
        }
        if rc != 0:
            return False, message, details
        if display_index == 0:
            renderer_ok, renderer_message = restart_display_renderer(display_index)
            renderer_action = 'restarted'
        else:
            renderer_ok, renderer_message, renderer_action = refresh_or_start_display_renderer(display_index)
        details[f'renderer_{renderer_action}'] = renderer_ok
        details[f'renderer_{renderer_action}_message'] = renderer_message
        if not renderer_ok:
            return False, _bound_hardware_message(
                f'{message}; renderer {renderer_action} failed: {renderer_message}'
            ), details
        return True, _bound_hardware_message(f'{message}; renderer {renderer_action}'), details
    rc, out, err = _run_list(
        ['wlr-randr', '--output', connector, requested],
        timeout=10,
        env=env,
    )
    message = _bound_hardware_message(out or err or ('display enabled' if state == 'on' else 'display disabled'))
    details = {
        'display_index': display_index,
        'connector': connector,
        'state': state,
        'method': 'wlr-randr',
        'return_code': rc,
    }
    if rc != 0:
        return False, message, details
    if state == 'off':
        renderer_ok, renderer_message = stop_display_renderer(display_index)
        details['renderer_stopped'] = renderer_ok
        details['renderer_stop_message'] = renderer_message
        if not renderer_ok:
            return False, _bound_hardware_message(
                f'{message}; renderer suspend failed: {renderer_message}'
            ), details
        return True, _bound_hardware_message(f'{message}; renderer suspended'), details
    renderer_ok, renderer_message, renderer_action = refresh_or_start_display_renderer(display_index)
    details[f'renderer_{renderer_action}'] = renderer_ok
    details[f'renderer_{renderer_action}_message'] = renderer_message
    if not renderer_ok:
        return False, _bound_hardware_message(
            f'{message}; renderer {renderer_action} failed: {renderer_message}'
        ), details
    return True, _bound_hardware_message(f'{message}; renderer {renderer_action}'), details


def sync_display_renderer_power_state(display_index: int | None, state: str) -> tuple[bool, str, dict]:
    """Match renderer state to a successful DDC/CEC power transition."""
    if display_index is None:
        return True, 'display renderer state unchanged because display index is unavailable', {}
    if state == 'off':
        ok, message = stop_display_renderer(display_index)
        return ok, message, {'renderer_stopped': ok, 'renderer_stop_message': message}
    if state == 'on' and not display_renderer_active(display_index):
        ok, message = start_display_renderer(display_index)
        return ok, message, {'renderer_started': ok, 'renderer_start_message': message}
    return True, 'display renderer already active', {'renderer_started': False}


def _upload_preview_frame(server: str, client_id: str, display_index: int, frame: bytes, cache_dir: Path) -> tuple[bool, str]:
    token = _preview_token(cache_dir)
    if not token:
        return False, 'client authentication token is unavailable'
    url = (server.rstrip('/') + '/clients/' + urllib.request.quote(client_id, safe='') +
           '/screenshot?display=' + str(display_index))
    request = urllib.request.Request(
        url,
        data=frame,
        method='POST',
        headers={
            'Content-Type': 'image/png',
            'X-SCREENTRA-CLIENT-TOKEN': token,
        },
    )
    try:
        with urlopen_ripley(request, timeout=20, cache_dir=cache_dir) as response:
            if response.status not in (200, 204):
                return False, f'upload returned HTTP {response.status}'
        return True, ''
    except Exception as exc:
        return False, f'upload failed: {exc}'


MAX_PREVIEW_FRAME_BYTES = 16 * 1024 * 1024
MAX_WLR_JSON_BYTES = 1 << 20
MAX_WLR_OUTPUTS = 32


def _require_bounded_text(value: str, maximum: int) -> str:
    if not isinstance(value, str) or len(value.encode('utf-8')) > maximum:
        raise ValueError('process text exceeds its bound')
    return value


def _bounded_check_output(args: list[str], maximum: int, timeout: float, env: dict[str, str] | None = None) -> str:
    process = subprocess.Popen(
        args,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        env=env,
    )
    assert process.stdout is not None
    chunks: list[bytes] = []
    total = 0
    deadline = time.monotonic() + timeout
    try:
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise subprocess.TimeoutExpired(args, timeout)
            ready, _, _ = select.select([process.stdout], [], [], remaining)
            if not ready:
                raise subprocess.TimeoutExpired(args, timeout)
            chunk = os.read(process.stdout.fileno(), min(65536, maximum + 1 - total))
            if not chunk:
                break
            total += len(chunk)
            if total > maximum:
                raise ValueError('process output exceeds its bound')
            chunks.append(chunk)
        remaining = deadline - time.monotonic()
        returncode = process.wait(timeout=max(remaining, 0.001))
        if returncode != 0:
            raise subprocess.CalledProcessError(returncode, args)
        return b''.join(chunks).decode('utf-8')
    except BaseException:
        if process.poll() is None:
            process.kill()
        try:
            process.wait(timeout=1)
        except Exception:
            pass
        raise
    finally:
        process.stdout.close()


def _bounded_capture_stdout(args: list[str], maximum: int, timeout: float, env: dict[str, str] | None = None) -> tuple[int, bytes]:
    process = subprocess.Popen(
        args,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        env=env,
    )
    assert process.stdout is not None
    chunks: list[bytes] = []
    total = 0
    deadline = time.monotonic() + timeout
    try:
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise subprocess.TimeoutExpired(args, timeout)
            ready, _, _ = select.select([process.stdout], [], [], remaining)
            if not ready:
                raise subprocess.TimeoutExpired(args, timeout)
            chunk = os.read(process.stdout.fileno(), min(65536, maximum + 1 - total))
            if not chunk:
                break
            total += len(chunk)
            if total > maximum:
                raise ValueError('process output exceeds its bound')
            chunks.append(chunk)
        remaining = deadline - time.monotonic()
        returncode = process.wait(timeout=max(remaining, 0.001))
        return returncode, b''.join(chunks)
    except BaseException:
        if process.poll() is None:
            process.kill()
        try:
            process.wait(timeout=1)
        except Exception:
            pass
        raise
    finally:
        process.stdout.close()


def _validate_preview_frame(frame: bytes) -> bytes:
    if not isinstance(frame, bytes) or not frame or len(frame) > MAX_PREVIEW_FRAME_BYTES:
        raise ValueError('preview frame is not bounded')
    return frame


def run_preview_loop(server: str, client_id: str, cache_dir: Path, display_index: int, interval: int, duration: int) -> int:
    """Capture one physical Wayland display until stopped or the session expires."""
    pid_path = _preview_pid_path(cache_dir, display_index)
    state_path = _preview_state_path(cache_dir, display_index)
    connector = _preview_connector(cache_dir, display_index)
    if shutil.which('grim') is None:
        _write_preview_state(cache_dir, display_index, {'status': 'unavailable', 'message': 'grim is not installed'})
        return 1
    if not connector:
        _write_preview_state(cache_dir, display_index, {'status': 'unavailable', 'message': 'physical display connector is unavailable'})
        return 1
    started = time.time()
    _write_preview_state(cache_dir, display_index, {'status': 'starting', 'connector': connector, 'started_at': started})
    try:
        while time.time() - started < duration:
            command = ['grim', '-o', connector, '-']
            try:
                returncode, frame = _bounded_capture_stdout(
                    command, MAX_PREVIEW_FRAME_BYTES, 20, env=_preview_wayland_env()
                )
            except ValueError:
                _write_preview_state(cache_dir, display_index, {'status': 'unavailable', 'connector': connector, 'message': 'grim capture exceeded the preview frame bound'})
                time.sleep(interval)
                continue
            except Exception as exc:
                _write_preview_state(cache_dir, display_index, {'status': 'error', 'connector': connector, 'message': f'capture failed: {_bound_hardware_message(str(exc))}'})
                time.sleep(interval)
                continue
            try:
                frame = _validate_preview_frame(frame)
            except ValueError:
                _write_preview_state(cache_dir, display_index, {'status': 'unavailable', 'connector': connector, 'message': 'grim capture exceeded the preview frame bound'})
                time.sleep(interval)
                continue
            if returncode != 0:
                _write_preview_state(cache_dir, display_index, {'status': 'unavailable', 'connector': connector, 'message': 'grim could not capture the display'})
                time.sleep(interval)
                continue
            ok, message = _upload_preview_frame(server, client_id, display_index, frame, cache_dir)
            if ok:
                _write_preview_state(cache_dir, display_index, {
                    'status': 'streaming', 'connector': connector, 'started_at': started,
                    'last_frame_at': time.time(), 'bytes': len(frame),
                })
            else:
                _write_preview_state(cache_dir, display_index, {'status': 'error', 'connector': connector, 'message': message})
            time.sleep(interval)
    finally:
        try:
            if _read_bounded_text(pid_path, 64).strip() == str(os.getpid()):
                pid_path.unlink()
        except Exception:
            pass
        try:
            state = _read_json_file(state_path, {})
            state.update({'status': 'stopped', 'stopped_at': time.time()})
            _write_preview_state(cache_dir, display_index, state)
        except Exception:
            pass
    return 0


def _validate_preview_pid(value: str) -> int:
    if not isinstance(value, str) or re.fullmatch(r'[1-9][0-9]{0,6}', value) is None:
        raise ValueError('preview process id is invalid')
    pid = int(value)
    if pid > 4_194_304:
        raise ValueError('preview process id is outside the supported range')
    return pid


def _preview_process_alive(pid_path: Path) -> bool:
    try:
        pid = _validate_preview_pid(_read_bounded_text(pid_path, 64).strip())
        os.kill(pid, 0)
        return True
    except Exception:
        return False


def start_display_preview(ctx: dict, display_index: int, payload: dict) -> tuple[bool, str, dict]:
    if not isinstance(payload, dict):
        return False, 'preview payload must be an object', {}
    cache_dir = Path(ctx['cache_dir'])
    _ensure_real_directory(cache_dir, create=True)
    if shutil.which('grim') is None:
        message = 'grim is not installed on this client'
        _write_preview_state(cache_dir, display_index, {'status': 'unavailable', 'message': message})
        return False, message, {'display_index': display_index}
    if _preview_connector(cache_dir, display_index) is None:
        message = 'physical display connector is unavailable'
        _write_preview_state(cache_dir, display_index, {'status': 'unavailable', 'message': message})
        return False, message, {'display_index': display_index}
    pid_path = _preview_pid_path(cache_dir, display_index)
    if _preview_process_alive(pid_path):
        return True, 'display preview is already running', {'display_index': display_index}
    try:
        raw_interval = payload.get('interval_seconds', 5)
        raw_duration = payload.get('duration_seconds', 120)
        if any(isinstance(value, bool) or not isinstance(value, int) for value in (raw_interval, raw_duration)):
            raise ValueError
        interval = max(1, min(raw_interval, 30))
        duration = max(10, min(raw_duration, 300))
    except (TypeError, ValueError, OverflowError):
        return False, 'preview interval and duration must be numeric', {}
    command = [
        sys.executable, str(Path(__file__).resolve()), '--preview-loop',
        '--server', ctx['server'], '--client-id', ctx['client_id'],
        '--cache-dir', str(cache_dir), '--display-index', str(display_index),
        '--preview-interval', str(interval), '--preview-duration', str(duration),
    ]
    try:
        process = subprocess.Popen(
            command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL, start_new_session=True,
        )
        _atomic_write_text(pid_path, str(process.pid))
        time.sleep(0.05)
        if process.poll() is not None:
            state = _read_json_file(_preview_state_path(cache_dir, display_index), {})
            try:
                pid_path.unlink()
            except FileNotFoundError:
                pass
            return False, state.get('message') or 'display preview process exited immediately', state
        return True, 'display preview started', {'display_index': display_index, 'interval_seconds': interval, 'duration_seconds': duration}
    except Exception as exc:
        return False, f'display preview could not start: {_bound_hardware_message(str(exc))}', {}


def _terminate_preview_process(pid: int, timeout: float = 2.0) -> bool:
    """Terminate a preview child and reap it before reporting success."""
    deadline = time.monotonic() + max(0.1, min(timeout, 10.0))
    try:
        os.kill(pid, signal.SIGTERM)
    except ProcessLookupError:
        return True
    except OSError:
        return False
    while time.monotonic() < deadline:
        try:
            waited, _ = os.waitpid(pid, os.WNOHANG)
            if waited == pid:
                return True
        except ChildProcessError:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                return True
            except OSError:
                return False
        except OSError:
            return False
        time.sleep(0.05)
    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        return True
    except OSError:
        return False
    while time.monotonic() < deadline + 1.0:
        try:
            waited, _ = os.waitpid(pid, os.WNOHANG)
            if waited == pid:
                return True
        except ChildProcessError:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                return True
            except OSError:
                return False
        except OSError:
            return False
        time.sleep(0.05)
    return False


def stop_display_preview(ctx: dict, display_index: int) -> tuple[bool, str, dict]:
    cache_dir = Path(ctx['cache_dir'])
    pid_path = _preview_pid_path(cache_dir, display_index)
    try:
        pid = _validate_preview_pid(_read_bounded_text(pid_path, 64).strip())
    except Exception:
        pid = None
    if pid is not None and not _terminate_preview_process(pid):
        return False, 'display preview could not stop before its timeout', {}
    try:
        pid_path.unlink()
    except FileNotFoundError:
        pass
    _write_preview_state(cache_dir, display_index, {'status': 'stopped', 'stopped_at': time.time()})
    return True, 'display preview stopped', {'display_index': display_index}


def fetch_config(server: str, client_id: str, cache_dir: Path, display_index: int | None = None) -> bool:
    token = _preview_token(cache_dir)
    if not token:
        print('config refresh skipped: client authentication token is unavailable', flush=True)
        return False
    if display_index is None:
        url = server.rstrip('/') + '/api/clients/' + urllib.request.quote(client_id, safe='') + '/config'
        target = 'assigned-layout.json'
    else:
        url = (server.rstrip('/') + '/api/clients/' + urllib.request.quote(client_id, safe='') +
               '/displays/' + str(display_index) + '/config')
        target = f'assigned-layout-display-{display_index}.json'
    try:
        request = urllib.request.Request(
            url,
            headers={'X-SCREENTRA-CLIENT-TOKEN': token},
        )
        with urlopen_ripley(request, timeout=10, cache_dir=cache_dir) as r:
            data = json.loads(_read_bounded_response(r, MAX_SERVER_RESPONSE_BYTES))
        # The server display-config payload does not include local-admin theme.
        try:
            previous = _read_json_file(cache_dir / 'client-config.json', {})
            if previous.get('theme'):
                data['theme'] = previous['theme']
        except Exception:
            pass
        _ensure_real_directory(cache_dir, create=True)
        # Keep the complete response for heartbeat acknowledgement. Secondary
        # displays retain their own metadata; their layout cache remains layout-only
        # for the local renderer.
        if display_index is None or display_index == 0:
            _atomic_write_text(Path(cache_dir, 'client-config.json'), json.dumps(data, indent=2))
        else:
            _atomic_write_text(Path(cache_dir, f'display-config-{display_index}.json'), json.dumps(data, indent=2))
        if data.get('layout') is not None:
            _atomic_write_text(Path(cache_dir, target), json.dumps(data['layout'], indent=2))
            if display_index in (None, 0):
                _atomic_write_text(Path(cache_dir, 'assigned-layout.json'), json.dumps(data['layout'], indent=2))
        else:
            # Clear stale per-display and legacy display-0 layout caches when assignment is cleared.
            stale_files = [Path(cache_dir, target)]
            if display_index in (None, 0):
                stale_files.append(Path(cache_dir, 'assigned-layout.json'))
            for stale in stale_files:
                try:
                    stale.unlink()
                except FileNotFoundError:
                    pass
        return True
    except Exception as e:
        print(f'config refresh failed: {e}', flush=True)
        return False


def fetch_all_display_configs(server: str, client_id: str, cache_dir: Path) -> bool:
    """Refresh all known display layout caches after a scene/multi-display publish."""
    try:
        url = server.rstrip('/') + '/api/clients/' + urllib.request.quote(client_id, safe='') + '/displays'
        token = _preview_token(cache_dir)
        if not token:
            raise RuntimeError('client authentication token is unavailable')
        request = urllib.request.Request(
            url,
            headers={'X-SCREENTRA-CLIENT-TOKEN': token},
        )
        with urlopen_ripley(request, timeout=10, cache_dir=cache_dir) as r:
            displays = json.loads(_read_bounded_response(r, MAX_SERVER_RESPONSE_BYTES))
        ok = True
        seen = set()
        for d in displays:
            idx = d.get('display_index')
            if idx is None:
                continue
            try:
                idx = int(idx)
            except Exception:
                continue
            seen.add(idx)
            ok = fetch_config(server, client_id, cache_dir, display_index=idx) and ok
        # For known stale per-display caches not reported anymore, leave them alone;
        # heartbeat/display detection owns lifecycle. Missing assignment for a reported
        # display is cleared by fetch_config(display_index=idx).
        return ok
    except Exception as e:
        print(f'all-display config refresh failed: {e}', flush=True)
        return False


def _write_update_request_marker(path: Path, marker: dict) -> None:
    parent = path.parent
    metadata = os.lstat(parent)
    if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
        raise ValueError('update request parent is not a real directory')
    raw = json.dumps(marker, separators=(',', ':'), allow_nan=False).encode('utf-8')
    if len(raw) > 4096:
        raise ValueError('client update refused: request marker is too large')
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=f'.{path.name}.', suffix='.tmp', dir=str(parent)
    )
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, 'wb') as handle:
            handle.write(raw)
        os.chmod(temporary, 0o600)
        os.replace(temporary, path)
        temporary = None
    finally:
        if temporary is not None:
            try:
                temporary.unlink()
            except FileNotFoundError:
                pass


def update_client(server: str, client_id: str, cache_dir: Path, payload: dict | None) -> tuple[bool, str, dict]:
    """Request the root-owned verifier; never download or execute as the player."""
    payload = payload or {}
    if not isinstance(payload, dict):
        return False, 'Client update payload must be an object', {}
    request_path = Path('/var/lib/screentra-cast/update/request')
    details = {'request_path': str(request_path), 'client_id': client_id or None}
    if payload.get('dry_run'):
        details['dry_run'] = True
        return True, 'would request the root-owned signed updater', details
    if not request_path.parent.is_dir():
        return False, 'client update request failed: root updater directory is unavailable', details
    marker = {
        'requested_at': datetime.datetime.now(datetime.timezone.utc).isoformat().replace('+00:00', 'Z'),
        'client_id': client_id or '',
        'reason': 'server-command',
    }
    try:
        _write_update_request_marker(request_path, marker)
        return True, 'verified root client updater requested', details
    except Exception as e:
        details['error'] = _bound_hardware_message(str(e))
        return False, f'client update request failed: {_bound_hardware_message(str(e))}', details


def execute(action: str, payload: dict | None, ctx: dict) -> dict:
    """Run a single command and return a result dict."""
    started = datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None).isoformat() + 'Z'
    if action == 'client_service_status':
        try:
            request = _STATUS_REQUEST_ADMISSION.validate_status_request(payload)
            evidence = _STATUS_REQUEST_ADMISSION.build_status_request_evidence(request)
        except ValueError as exc:
            return {
                'action': action, 'ok': False, 'code': 'invalid_payload',
                'execution_enabled': False, 'message': str(exc), 'started_at': started,
            }
        return {
            'action': action, 'ok': True, 'code': 'execution_disabled',
            'execution_enabled': False, 'state': 'disabled',
            'message': 'client service runtime execution is disabled',
            'details': dict(evidence),
            'started_at': started,
        }
    if action == 'client_service_rollback_request':
        try:
            request = _ROLLBACK_REQUEST_ADMISSION.validate_rollback_request(payload)
            evidence = _ROLLBACK_REQUEST_ADMISSION.build_rollback_request_evidence(request)
        except ValueError as exc:
            return {
                'action': action, 'ok': False, 'code': 'invalid_payload',
                'execution_enabled': False, 'message': str(exc), 'started_at': started,
            }
        return {
            'action': action, 'ok': False, 'code': 'execution_disabled',
            'execution_enabled': False, 'state': 'disabled',
            'status': evidence['status'],
            'message': 'client service rollback is disabled',
            'details': dict(evidence),
            'started_at': started,
        }
    if action == 'client_service_transcribe_request':
        try:
            request = _TRANSCRIPTION_REQUEST_ADMISSION.validate_transcription_request(payload)
            evidence = _TRANSCRIPTION_REQUEST_ADMISSION.build_transcription_request_evidence(request)
        except ValueError as exc:
            return {
                'action': action, 'ok': False, 'code': 'invalid_payload',
                'execution_enabled': False, 'message': str(exc), 'started_at': started,
            }
        details = dict(evidence)
        details.update({'audio_bytes': 0, 'transcript': None})
        return {
            'action': action, 'ok': False, 'code': 'execution_disabled',
            'execution_enabled': False, 'state': 'disabled', 'status': evidence['status'],
            'message': 'client service transcription is disabled',
            'details': details,
            'started_at': started,
        }
    payload = {} if payload is None else payload
    if not isinstance(payload, dict):
        return {'action': action, 'ok': False, 'code': 'invalid_payload', 'message': 'client command payload must be an object', 'started_at': started}
    if action not in ALLOWED_CLIENT_COMMAND_ACTIONS:
        return {
            'action': action, 'ok': False, 'code': 'unsupported_action',
            'execution_enabled': False, 'message': f'unknown action: {action}',
            'started_at': started,
        }
    raw_display_index = payload.get('display_index')
    if raw_display_index is None:
        display_index = None
    else:
        try:
            display_index = _validate_display_index(raw_display_index)
        except ValueError as exc:
            return {'action': action, 'ok': False, 'code': 'invalid_payload', 'message': str(exc), 'started_at': started}
    has_user = has_systemctl_user()

    def unit(base: str) -> str:
        return f'{base}@{display_index}.service' if display_index is not None else f'{base}.service'

    if action == 'restart_renderer':
        if has_user:
            ok, msg = systemctl_user('restart', unit('screentra-client-renderer'))
            if ok:
                return {'action': action, 'display_index': display_index, 'ok': True, 'message': msg, 'started_at': started}
        ok, msg = restart_system_kiosk()
        return {'action': action, 'display_index': display_index, 'ok': ok,
                'message': (f'kiosk service restarted; renderer display {display_index if display_index is not None else 0} refreshed'
                            if ok else f'renderer restart failed: {msg}'), 'details': {'scope': 'client_kiosk_service', 'systemd_message': msg}, 'started_at': started}

    if action == 'restart_kiosk':
        if has_user:
            ok, msg = systemctl_user('restart', unit('screentra-kiosk-browser'))
            if ok:
                return {'action': action, 'display_index': display_index, 'ok': True, 'message': msg, 'started_at': started}
        ok, msg = restart_system_kiosk()
        return {'action': action, 'display_index': display_index, 'ok': ok,
                'message': 'kiosk service restarted' if ok else f'kiosk restart failed: {msg}',
                'details': {'scope': 'client_kiosk_service', 'systemd_message': msg}, 'started_at': started}

    # Alias used by the touchscreen selection flow. Forward to the display-scoped
    # kiosk restart unit so the queued action is no longer dropped as unknown.
    if action == 'restart_kiosk_display':
        if has_user:
            ok, msg = systemctl_user('restart', unit('screentra-kiosk-browser'))
            if ok:
                return {'action': 'restart_kiosk', 'display_index': display_index, 'ok': True, 'message': msg, 'started_at': started}
        ok, msg = restart_system_kiosk()
        return {'action': 'restart_kiosk', 'display_index': display_index, 'ok': ok,
                'message': 'kiosk service restarted' if ok else f'kiosk restart failed: {msg}',
                'details': {'scope': 'client_kiosk_service', 'systemd_message': msg}, 'started_at': started}

    if action == 'reload_layout':
        cache_path = Path(ctx['cache_dir']) / 'client-config.json'
        requested_orientation = payload.get('orientation')
        try:
            if requested_orientation is not None and not isinstance(requested_orientation, str):
                raise ValueError('orientation must be a string')
            all_displays = _validate_optional_bool(payload.get('all_displays', False), 'all_displays')
        except ValueError as exc:
            return {'action': action, 'display_index': display_index, 'ok': False, 'code': 'invalid_payload', 'message': str(exc), 'started_at': started}
        if requested_orientation is not None and requested_orientation not in {'normal', 'flipped', 'rotated_left', 'rotated_right'}:
            return {'action': action, 'display_index': display_index, 'ok': False, 'message': 'invalid orientation', 'started_at': started}
        try:
            before_orientation = _read_json_file(cache_path, {}).get('orientation', 'normal')
        except Exception:
            before_orientation = 'normal'
        if all_displays or display_index is None:
            ok = fetch_all_display_configs(ctx['server'], ctx['client_id'], Path(ctx['cache_dir']))
            after_orientation = before_orientation
            try:
                after_orientation = _read_json_file(cache_path, {}).get('orientation', 'normal')
            except Exception:
                pass
            restarted = False
            restart_message = ''
            if ok and (after_orientation != before_orientation or (requested_orientation is not None and after_orientation == requested_orientation)):
                rc, out, err = _restart_kiosk(0)
                restarted = rc == 0
                restart_message = _bound_hardware_message(out or err)
            return {'action': action, 'display_index': display_index, 'all_displays': True, 'ok': ok and (restarted or (after_orientation == before_orientation and requested_orientation is None)), 'orientation_changed': after_orientation != before_orientation or requested_orientation is not None, 'kiosk_restarted': restarted, 'message': 'all display configs re-fetched' + ('; kiosk restarted for orientation change' if restarted else (': ' + restart_message if restart_message else '')), 'started_at': started}
        ok = fetch_config(ctx['server'], ctx['client_id'], Path(ctx['cache_dir']), display_index=display_index)
        after_orientation = before_orientation
        try:
            after_orientation = _read_json_file(cache_path, {}).get('orientation', 'normal')
        except Exception:
            pass
        restarted = False
        restart_message = ''
        if ok and (after_orientation != before_orientation or (requested_orientation is not None and after_orientation == requested_orientation)):
            restart_index = display_index if display_index is not None else 0
            rc, out, err = _restart_kiosk(restart_index)
            restarted = rc == 0
            restart_message = _bound_hardware_message(out or err)
        return {'action': action, 'display_index': display_index, 'ok': ok and (restarted or (after_orientation == before_orientation and requested_orientation is None)), 'orientation_changed': after_orientation != before_orientation or requested_orientation is not None, 'kiosk_restarted': restarted, 'message': 'config re-fetched' + ('; kiosk restarted for orientation change' if restarted else (': ' + restart_message if restart_message else '')), 'started_at': started}

    if action == 'refresh_cache':
        try:
            all_displays = _validate_optional_bool(payload.get('all_displays', False), 'all_displays')
        except ValueError as exc:
            return {'action': action, 'display_index': display_index, 'ok': False, 'code': 'invalid_payload', 'message': str(exc), 'started_at': started}
        if all_displays or display_index is None:
            ok = fetch_all_display_configs(ctx['server'], ctx['client_id'], Path(ctx['cache_dir']))
            return {'action': action, 'display_index': display_index, 'all_displays': True, 'ok': ok, 'message': 'all display caches refreshed' if ok else 'one or more display cache refreshes failed', 'started_at': started}
        ok = fetch_config(ctx['server'], ctx['client_id'], Path(ctx['cache_dir']), display_index=display_index)
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': 'cache refreshed' if ok else 'cache refresh failed', 'started_at': started}

    if action == 'update_client':
        ok, msg, details = update_client(ctx['server'], ctx['client_id'], Path(ctx['cache_dir']), payload)
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'set_display_count':
        ok, msg, details = apply_display_count(Path(ctx['cache_dir']), payload.get('max_displays'))
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'set_touch_binding':
        try:
            ok, msg, details = apply_touch_binding(Path(ctx['cache_dir']), payload)
        except (TypeError, ValueError, OverflowError) as exc:
            return {'action': action, 'display_index': display_index, 'ok': False, 'code': 'invalid_payload', 'message': str(exc), 'started_at': started}
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'bluetooth_scan':
        ok, msg, details = bluetooth_scan(payload)
        return {'action': action, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'bluetooth_connect':
        ok, msg, details = bluetooth_connect(payload)
        return {'action': action, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'audio_list':
        ok, msg, details = audio_list()
        return {'action': action, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'audio_set_default':
        ok, msg, details = audio_set_default(payload)
        return {'action': action, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'audio_set_volume':
        ok, msg, details = audio_set_volume(payload)
        return {'action': action, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'restart_client':
        ok, msg, details = restart_client()
        return {'action': action, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'start_display_preview':
        if display_index is None or display_index < 0 or display_index > 3:
            return {'action': action, 'ok': False, 'message': 'a display index from 0 to 3 is required', 'started_at': started}
        ok, msg, details = start_display_preview(ctx, display_index, payload)
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'stop_display_preview':
        if display_index is None or display_index < 0 or display_index > 3:
            return {'action': action, 'ok': False, 'message': 'a display index from 0 to 3 is required', 'started_at': started}
        ok, msg, details = stop_display_preview(ctx, display_index)
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    # ── Scheduled DDC display settings ────────────────────────────────────────
    if action == 'display_settings':
        try:
            validate_pending_command({'client_id': ctx.get('client_id', ''), 'action': action, 'payload': payload}, ctx.get('client_id', ''))
        except ValueError as exc:
            return {'action': action, 'display_index': display_index, 'ok': False, 'code': 'invalid_payload', 'message': str(exc), 'started_at': started}
        results = []
        for field, vcp in (('brightness', '10'), ('contrast', '12')):
            if field not in payload:
                continue
            ok, msg = apply_ddc_control(vcp, payload[field])
            results.append({'setting': field, 'vcp': vcp, 'value': payload[field], 'ok': ok, 'message': msg})
        succeeded = sum(1 for result in results if result['ok'])
        ok = succeeded == len(results)
        return {
            'action': action, 'display_index': display_index, 'ok': ok,
            'partial': 0 < succeeded < len(results), 'message': 'DDC display settings applied' if ok else ('DDC display settings partially applied' if succeeded else 'DDC display settings failed'),
            'details': {'settings': results, **{result['setting']: result for result in results}}, 'started_at': started,
        }

    if action == 'display_power':
        state = payload.get('state')
        ok, message, details = apply_display_power(Path(ctx['cache_dir']), display_index, state)
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': message, 'details': details, 'started_at': started}

    # ── Display control (DDC/CI + CEC) ────────────────────────────────────────
    if action == 'ddc_set':
        # payload: { "vcp": "10", "value": 50 }  brightness
        # or { "vcp": "D6", "value": 1 }          power on OSD addr 0
        # optional: { "bus": "1" }                specific display bus
        # optional: { "has_layout": true }        retry detect if display not found
        try:
            raw_vcp = payload.get('vcp', '')
            if isinstance(raw_vcp, int) and not isinstance(raw_vcp, bool):
                vcp = 'D6' if raw_vcp == 6 else str(raw_vcp)
            else:
                vcp = raw_vcp
            value = _bounded_integer_input(payload.get('value', 0), 0, 65535, 'DDC value')
            bus = payload.get('bus')
            has_layout = payload.get('has_layout', False)
            if not isinstance(vcp, str) or (bus is not None and not isinstance(bus, str)) or not isinstance(has_layout, bool):
                raise ValueError('invalid DDC payload')
            ok, msg = apply_ddc_control(vcp, value, bus=bus, has_layout=has_layout)
        except (TypeError, ValueError, OverflowError) as exc:
            return {'action': action, 'display_index': display_index, 'ok': False, 'code': 'invalid_payload', 'message': str(exc), 'started_at': started}
        details = {}
        if ok and vcp.lower() in {'6', 'd6'} and value in {1, 2, 3, 4}:
            render_state = 'on' if value == 1 else 'off'
            render_ok, render_message, render_details = sync_display_renderer_power_state(display_index, render_state)
            details.update(render_details)
            details['render_state'] = render_state
            if not render_ok:
                return {
                    'action': action, 'display_index': display_index, 'ok': False,
                    'partial': True, 'message': f'{msg}; renderer transition failed: {render_message}',
                    'details': details, 'started_at': started,
                }
            msg = f'{msg}; {render_message}'
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'cec_send':
        # payload: { "cmd": "pow 0" }   power on OSD addr 0
        # or { "cmd": "standby 0" }    standby/off OSD addr 0
        # or { "cmd": "is 1" }          input HDMI-2
        try:
            cmd = payload.get('cmd', '')
            ok, msg = apply_cec_command(cmd)
        except (TypeError, ValueError, OverflowError) as exc:
            return {'action': action, 'display_index': display_index, 'ok': False, 'code': 'invalid_payload', 'message': str(exc), 'started_at': started}
        details = {}
        if ok and isinstance(cmd, str) and (cmd.startswith('pow ') or cmd.startswith('standby ')):
            render_state = 'on' if cmd.startswith('pow ') else 'off'
            render_ok, render_message, render_details = sync_display_renderer_power_state(display_index, render_state)
            details.update(render_details)
            details['render_state'] = render_state
            if not render_ok:
                return {
                    'action': action, 'display_index': display_index, 'ok': False,
                    'partial': True, 'message': f'{msg}; renderer transition failed: {render_message}',
                    'details': details, 'started_at': started,
                }
            msg = f'{msg}; {render_message}'
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'ir_send':
        # IR control — stub; hardware integration for later
        return {'action': action, 'display_index': display_index, 'ok': False,
                'message': 'IR control not yet implemented. Set method to DDC or CEC.',
                'started_at': started}

    return {'action': action, 'display_index': display_index, 'ok': False,
            'code': 'unsupported_action', 'execution_enabled': False,
            'message': f'unknown action: {action}', 'started_at': started}


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument('--pending-file', default=os.environ.get('RIPLEY_PENDING_FILE'))
    ap.add_argument('--result-file', default=os.environ.get('RIPLEY_RESULT_FILE'))
    ap.add_argument('--server', default=os.environ.get('RIPLEY_SERVER_URL'))
    ap.add_argument('--client-id', default=os.environ.get('RIPLEY_CLIENT_ID'))
    ap.add_argument('--cache-dir', default=os.environ.get('RIPLEY_CLIENT_CACHE_DIR', os.path.expanduser('~/.local/share/ripley-player-client/cache')))
    ap.add_argument('--watch', action='store_true', help='Loop, processing new pending files as they appear')
    ap.add_argument('--watch-interval', type=float, default=2.0)
    ap.add_argument('--preview-loop', action='store_true', help=argparse.SUPPRESS)
    ap.add_argument('--display-index', type=int)
    ap.add_argument('--preview-interval', type=int, default=5)
    ap.add_argument('--preview-duration', type=int, default=120)
    args = ap.parse_args()

    try:
        args.server = _server_origin(args.server)
    except ValueError as exc:
        ap.error(str(exc))

    if args.preview_loop:
        if not args.client_id or not args.cache_dir or args.display_index is None:
            ap.error('--preview-loop requires --client-id, --cache-dir, and --display-index')
        return run_preview_loop(
            args.server, args.client_id, Path(args.cache_dir), args.display_index,
            max(2, min(args.preview_interval, 30)), max(10, min(args.preview_duration, 300)),
        )

    if not args.pending_file:
        ap.error('--pending-file (or RIPLEY_PENDING_FILE) is required')

    pending_path = Path(args.pending_file)
    result_path = Path(args.result_file) if args.result_file else pending_path.with_name('command-result.json')
    _ensure_real_directory(result_path.parent, create=True)

    ctx = {
        'server': args.server,
        'client_id': args.client_id or '',
        'cache_dir': args.cache_dir,
    }

    def process_one():
        if not pending_path.exists():
            return False
        try:
            spec = _parse_pending_command(
                _read_bounded_text(pending_path, MAX_PENDING_BYTES)
            )
        except Exception as e:
            result = {'action': 'unknown', 'ok': False, 'message': f'bad pending file: {e}', 'started_at': datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None).isoformat() + 'Z'}
            _atomic_write_text(result_path, json.dumps(result, indent=2))
            try: pending_path.unlink()
            except Exception: pass
            return True
        try:
            validate_pending_command(spec, ctx['client_id'])
        except Exception as e:
            action = spec.get('action', 'unknown') if isinstance(spec, dict) else 'unknown'
            result = {
                'action': action, 'ok': False, 'code': 'invalid_command',
                'execution_enabled': False, 'message': str(e),
                'started_at': datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None).isoformat() + 'Z',
                'client_id': ctx['client_id'] or None,
                'requested_at': spec.get('requested_at') if isinstance(spec, dict) else None,
            }
            _atomic_write_text(result_path, json.dumps(result, indent=2))
            try: pending_path.unlink()
            except Exception: pass
            return True
        action = spec.get('action', 'unknown')
        result = execute(action, spec.get('payload'), ctx)
        result['finished_at'] = datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None).isoformat() + 'Z'
        result['client_id'] = ctx['client_id'] or None
        result['requested_at'] = spec.get('requested_at')
        _atomic_write_text(result_path, json.dumps(result, indent=2))
        try: pending_path.unlink()
        except Exception: pass
        print(f'actor: {action} -> ok={result["ok"]} {result["message"]}', flush=True)
        return True

    if args.watch:
        while True:
            if process_one():
                continue
            time.sleep(args.watch_interval)
    else:
        processed = process_one()
        return 0 if processed else 0


if __name__ == '__main__':
    raise SystemExit(main())

PY_ACTOR
chmod +x "$ACTOR"
ln -sf "$ACTOR" "$BIN_DIR/screentra-client-actor"

cat > "$STATUS" <<'SH_STATUS'
#!/usr/bin/env bash
set -euo pipefail
INSTALL_DIR="${RIPLEY_CLIENT_DIR:-$HOME/.local/share/screentra-client}"
CACHE="$INSTALL_DIR/cache"
CONFIG="$CACHE/client-config.json"
RENDERER_URL="${RIPLEY_RENDERER_URL:-http://127.0.0.1:3900}"
SERVER_URL="${RIPLEY_SERVER_URL:-$(head -c 4096 "$INSTALL_DIR/server" 2>/dev/null || true)}"

echo "Screentra Cast Player Status"
echo "===================="
echo "Install dir: $INSTALL_DIR"
echo "Renderer:    $RENDERER_URL"
echo "Server:      ${SERVER_URL:-not configured}"
echo

echo "Cache files:"
ls -1 "$CACHE" 2>/dev/null || echo "  (none)"
echo

echo "Renderer health:"
if command -v curl >/dev/null 2>&1; then
  curl -fsS --max-time 4 --max-filesize 65536 "$RENDERER_URL/health" || echo "  renderer not reachable"
else
  RENDERER_URL="$RENDERER_URL" python3 - <<'PY' 2>/dev/null || echo "  renderer not reachable"
import os
import urllib.request
url = os.environ['RENDERER_URL'].rstrip('/') + '/health'
with urllib.request.urlopen(url, timeout=4) as response:
    data = response.read(65537)
if len(data) > 65536:
    raise ValueError('renderer health response exceeds its bound')
print(data.decode('utf-8'))
PY
fi
echo

if [ -f "$CONFIG" ]; then
  echo "Assigned layout:"
  CONFIG_PATH="$CONFIG" python3 - <<'PY'
import json
import os
import stat
config_path = os.environ['CONFIG_PATH']

def reject_duplicate_fields(pairs):
    value = {}
    for key, item in pairs:
        if key in value:
            raise ValueError('duplicate JSON field')
        value[key] = item
    return value

flags = os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0)
fd = os.open(config_path, flags)
try:
    metadata = os.fstat(fd)
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > (1 << 20):
        raise ValueError('client config is not a bounded regular file')
    raw = os.read(fd, (1 << 20) + 1)
finally:
    os.close(fd)
if len(raw) > (1 << 20):
    raise ValueError('client config exceeds its bound')
d = json.loads(
    raw.decode('utf-8'),
    object_pairs_hook=reject_duplicate_fields,
    parse_constant=lambda _: (_ for _ in ()).throw(ValueError('non-standard JSON constant')),
)
if not isinstance(d, dict):
    raise ValueError('client config must be an object')
print("  client_id:           ", d.get("client_id"))
print("  assigned_layout_id:  ", d.get("assigned_layout_id"))
print("  server_time:         ", d.get("server_time"))
layout=d.get("layout") or {}
if not isinstance(layout, dict):
    layout = {}
widgets = layout.get("widgets") or []
print("  layout name:         ", layout.get("name"))
print("  layout widgets:      ", min(len(widgets) if isinstance(widgets, list) else 0, 128))
PY
else
  echo "No cached client-config.json yet (heartbeat may not have run)."
fi
echo

if command -v systemctl >/dev/null 2>&1; then
  echo "Services:"
  for svc in screentra-client-heartbeat screentra-client-renderer screentra-kiosk-browser; do
    state=$(systemctl --user is-active "$svc.service" 2>/dev/null || echo "inactive")
    enabled=$(systemctl --user is-enabled "$svc.service" 2>/dev/null || echo "disabled")
    printf "  %-32s active=%-9s enabled=%s\n" "$svc" "$state" "$enabled"
  done
else
  echo "systemctl unavailable; skipping service status."
fi

echo
echo "Recent heartbeat log lines:"
LOG_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/screentra-client"
ls -1t "$LOG_DIR"/*.log 2>/dev/null | head -3 | while read f; do
  echo "--- $f ---"
  tail -n 5 "$f"
done || true

SH_STATUS
chmod +x "$STATUS"

cat > "$KIOSK_LAUNCHER" <<'SH_KIOSK'
#!/bin/bash
# screentra-kiosk.sh — Sway compositor plus one cached renderer/browser per display.
# The compositor is shared because one DRM device cannot be owned by multiple
# Sway instances. Each physical output gets its own local renderer and browser.
set -euo pipefail

LOG="/var/log/screentra-cast/kiosk.log"
BOARD_USER="${SCREENTRA_BOARD_USER:-board}"
BOARD_HOME="$(getent passwd "$BOARD_USER" | cut -d: -f6)"
: "${BOARD_HOME:=/home/$BOARD_USER}"
BOARD_UID="$(id -u "$BOARD_USER" 2>/dev/null || echo 1001)"
if [ -d "/run/user/${BOARD_UID}" ] && ! chattr -i "/run/user/${BOARD_UID}" 2>/dev/null; then
    XDG_RUNTIME_DIR="/run/user/${BOARD_UID}"
else
    XDG_RUNTIME_DIR="/run/${BOARD_USER}"
fi
BASE_PORT="${SCREENTRA_RENDER_BASE_PORT:-3900}"
CACHE_DIR="$BOARD_HOME/.local/share/screentra-client/cache"
CLIENT_DIR="$BOARD_HOME/.local/share/screentra-client"
CONFIG_JSON="$CLIENT_DIR/config.json"
SWAY_CONFIG_DIR="/run/screentra-cast/sway"

install -d -o root -g root -m 0755 /var/log/screentra-cast
touch "$LOG"
chmod 0640 "$LOG"
install -d -o root -g root -m 0755 /run/screentra-cast
log() { echo "[$(date)] $*" >> "$LOG"; }
log "screentra-kiosk.sh starting (PID=$$)"
log "Running as root, board=$BOARD_USER home=$BOARD_HOME"

mkdir -p "$XDG_RUNTIME_DIR" "$CACHE_DIR" "$SWAY_CONFIG_DIR"
chown "$BOARD_USER:$BOARD_USER" "$XDG_RUNTIME_DIR" "$CACHE_DIR"
chown root:root /run/screentra-cast "$SWAY_CONFIG_DIR"
chmod 0700 "$XDG_RUNTIME_DIR"
chown root:root "$SWAY_CONFIG_DIR"
chmod 0755 "$SWAY_CONFIG_DIR"

# Kill stale children from an earlier compositor/browser stack.
# 0.1.13: Ubuntu has no Debian chromium package; use whichever Chromium-family browser is installed.
KIOSK_BROWSER="${SCREENTRA_BROWSER_BIN:-}"
if [ -z "$KIOSK_BROWSER" ]; then
    for candidate in chromium chromium-browser google-chrome-stable google-chrome; do
        if command -v "$candidate" >/dev/null 2>&1; then KIOSK_BROWSER="$(command -v "$candidate")"; break; fi
    done
fi
KIOSK_BROWSER="${KIOSK_BROWSER:-chromium}"
for prog in sway chromium swaybg chrome; do
    pkill -9 -u "$BOARD_USER" "$prog" 2>/dev/null || true
done
sleep 1
# Chromium profiles are runtime state on the board tmpfs. Repeated kiosk
# restarts must not leave timestamped profiles behind until the tmpfs is full.
for profile in "$XDG_RUNTIME_DIR"/chromium-*; do
    [ -e "$profile" ] || continue
    rm -rf -- "$profile"
done

# Refresh connector names and modes before building the Sway output rules.
# AMD/DisplayPort hotplug can change DP-2 into DP-1 (or vice versa); using the
# stale mapping makes the browser show "No valid display found".
DISPLAY_GOVERNANCE="$CLIENT_DIR/screentra-display-governance.py"
if [ -f "$DISPLAY_GOVERNANCE" ]; then
    log "Refreshing DRM display mapping..."
    if ! sudo -u "$BOARD_USER" env HOME="$BOARD_HOME" python3 "$DISPLAY_GOVERNANCE" \
        --config-dir "$CLIENT_DIR" >> "$LOG" 2>&1; then
        log "WARNING: display mapping refresh failed; retaining prior mapping"
    fi
fi

# Produce index|connector|port rows for active connected displays. The local
# admin display-count cap is respected; a missing cap means all connected
# outputs. During boot, DRM connectors can take several seconds to appear, so
# retry governance/config reads before refusing to start without a physical display.
read_display_spec() {
    python3 - "$CONFIG_JSON" "$BASE_PORT" <<'PY'
import json, sys
from pathlib import Path
path = Path(sys.argv[1])
base = int(sys.argv[2])
try:
    if path.exists():
        with path.open('rb') as stream:
            raw = stream.read((1 << 20) + 1)
        if len(raw) > (1 << 20):
            raise ValueError('display config too large')
        cfg = json.loads(raw.decode('utf-8'))
    else:
        cfg = {}
except Exception:
    cfg = {}
displays = [d for d in (cfg.get('last_detected_displays') or [])
            if d.get('connected') and d.get('enabled', True) and d.get('connector')]
displays.sort(key=lambda d: int(d.get('display_index', 0)))
override = cfg.get('max_displays')
try:
    cap = max(1, int(override)) if override is not None else len(displays)
except (TypeError, ValueError):
    cap = len(displays)
for d in displays[:cap]:
    idx = int(d.get('display_index', 0))
    connector = str(d['connector'])
    print(f'{idx}|{connector}|{base + idx}')
PY
}

DISPLAY_SPEC=""
for attempt in $(seq 1 20); do
    DISPLAY_SPEC="$(read_display_spec)"
    if [ -n "$DISPLAY_SPEC" ]; then
        break
    fi
    if [ "$attempt" -lt 20 ]; then
        log "Waiting for physical DRM outputs (attempt $attempt/20)..."
        sleep 1
    fi
done
if [ -z "$DISPLAY_SPEC" ]; then
    log "ERROR: no active display mapping; refusing to start an empty compositor (exit 75; systemd will retry with backoff)"
    exit 75
fi
log "Active displays: $(printf '%s' "$DISPLAY_SPEC" | tr '\n' ' ')"

SWAY_TRANSFORM="normal"
ORIENTATION_FILE="$CACHE_DIR/client-config.json"
if [ -f "$ORIENTATION_FILE" ]; then
    ORIENTATION_VALUE="$(head -c 1048577 "$ORIENTATION_FILE" | python3 -c 'import json,sys; raw=sys.stdin.buffer.read(1048577)
if len(raw) > 1048576: raise SystemExit(2)
print(json.loads(raw.decode("utf-8")).get("orientation","normal"))' 2>/dev/null || echo normal)"
    case "$ORIENTATION_VALUE" in
        normal) SWAY_TRANSFORM="normal" ;;
        flipped) SWAY_TRANSFORM="180" ;;
        rotated_left) SWAY_TRANSFORM="270" ;;
        rotated_right) SWAY_TRANSFORM="90" ;;
    esac
fi

# Generate one Sway config for the DRM device. Each Chromium gets a distinct
# Wayland app_id and is moved to its physical output by connector name.
{
    printf 'seat * {\n    hide_cursor 3000\n}\n'
    printf 'output * {\n    transform %s\n}\n' "$SWAY_TRANSFORM"
    TOUCH_MAPPED=0
    while IFS='|' read -r idx connector port; do
        [ -n "$idx" ] || continue
        if [ "$TOUCH_MAPPED" -eq 0 ]; then
            # type:touch includes the SiS HID Touch Controller 1111:2073.
            printf 'input type:touch map_to_output %s\n' "$connector"
            TOUCH_MAPPED=1
        fi
        printf 'for_window [app_id="screentra-cast-display-%s"] move container to output %s\n' "$idx" "$connector"
        printf 'for_window [title="^Screentra Cast Display %s"] move container to output %s\n' "$idx" "$connector"
        printf 'for_window [app_id="screentra-cast-display-%s"] fullscreen enable\n' "$idx"
        printf 'for_window [app_id="screentra-cast-display-%s"] border none\n' "$idx"
        printf 'for_window [title="^Screentra Cast Display %s"] fullscreen enable\n' "$idx"
        printf 'for_window [title="^Screentra Cast Display %s"] border none\n' "$idx"
    done <<< "$DISPLAY_SPEC"
    if [ -n "${SCREENTRA_OUTPUT_MODE:-}" ]; then
        printf 'output * {\n    mode %s\n}\n' "$SCREENTRA_OUTPUT_MODE"
    fi
} > "$SWAY_CONFIG_DIR/config"
chown root:root "$SWAY_CONFIG_DIR/config"
chmod 0644 "$SWAY_CONFIG_DIR/config"
log "Sway config written"

RENDERER_PIDS=()
BROWSER_PIDS=()
SWAY_PID=""
cleanup() {
    trap - EXIT INT TERM
    for pid in "${BROWSER_PIDS[@]}" "${SWAY_PID}" "${RENDERER_PIDS[@]}"; do
        [ -n "$pid" ] && kill "$pid" 2>/dev/null || true
    done
}
trap cleanup EXIT INT TERM

# Start one renderer per display. RIPLEY_DISPLAY_INDEX is what the renderer
# uses for its display cache, assignment, connector, and port.
while IFS='|' read -r idx connector port; do
    [ -n "$idx" ] || continue
    log "Starting renderer display $idx ($connector) on :$port..."
    sudo -u "$BOARD_USER" env \
        XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" HOME="$BOARD_HOME" \
        RIPLEY_DISPLAY_INDEX="$idx" RIPLEY_RENDER_PORT="$port" \
        RIPLEY_RENDER_BASE_PORT="$BASE_PORT" \
        SCREENTRA_FFMPEG_BIN="${SCREENTRA_FFMPEG_BIN:-}" \
        SCREENTRA_FFMPEG_HWACCEL="${SCREENTRA_FFMPEG_HWACCEL:-}" \
        SCREENTRA_VAAPI_DEVICE="${SCREENTRA_VAAPI_DEVICE:-}" \
        SCREENTRA_CAMERA_MAX_FPS="${SCREENTRA_CAMERA_MAX_FPS:-}" \
        SCREENTRA_CAMERA_MAX_WIDTH="${SCREENTRA_CAMERA_MAX_WIDTH:-}" \
        SCREENTRA_LIVE_PLAYER_REDIRECT="${SCREENTRA_LIVE_PLAYER_REDIRECT:-}" \
        python3 "$CLIENT_DIR/screentra-client-renderer.py" \
        --host 127.0.0.1 --port "$port" --cache-dir "$CACHE_DIR" \
        >> "$LOG" 2>&1 &
    RENDERER_PIDS+=("$!")
done <<< "$DISPLAY_SPEC"

# Sway must be the sole DRM owner. The GLES2 workaround is only for AMD
# amdgpu devices that need it for reliable DRM scan-out. Other hardware uses
# wlroots' default renderer unless WLR_RENDERER is explicitly supplied.
select_wlr_renderer() {
    if [ -n "${WLR_RENDERER:-}" ]; then
        printf '%s' "$WLR_RENDERER"
        return
    fi
    local vendor_file vendor driver
    for vendor_file in /sys/class/drm/card*/device/vendor; do
        [ -r "$vendor_file" ] || continue
        vendor="$(cat "$vendor_file" 2>/dev/null || true)"
        driver="$(basename "$(readlink "${vendor_file%/vendor}/driver" 2>/dev/null || true)")"
        if [ "$vendor" = "0x1002" ] && [ "$driver" = "amdgpu" ]; then
            printf 'gles2'
            return
        fi
    done
}
WLR_RENDERER_SELECTED="$(select_wlr_renderer)"
SWAY_RENDERER_ENV=()
if [ -n "$WLR_RENDERER_SELECTED" ]; then
    SWAY_RENDERER_ENV+=("WLR_RENDERER=$WLR_RENDERER_SELECTED")
    log "Using Sway renderer override: $WLR_RENDERER_SELECTED"
else
    log "No AMD amdgpu renderer workaround required; using wlroots default renderer"
fi
select_wlr_drm_no_atomic() {
    if [ -n "${WLR_DRM_NO_ATOMIC:-}" ]; then
        printf '%s' "$WLR_DRM_NO_ATOMIC"
        return
    fi
    local vendor_file vendor driver
    for vendor_file in /sys/class/drm/card*/device/vendor; do
        [ -r "$vendor_file" ] || continue
        vendor="$(cat "$vendor_file" 2>/dev/null || true)"
        driver="$(basename "$(readlink "${vendor_file%/vendor}/driver" 2>/dev/null || true)")"
        if [ "$vendor" = "0x8086" ] && [ "$driver" = "i915" ]; then
            printf '1'
            return
        fi
    done
}
WLR_DRM_NO_ATOMIC_SELECTED="$(select_wlr_drm_no_atomic)"
if [ -n "$WLR_DRM_NO_ATOMIC_SELECTED" ]; then
    SWAY_RENDERER_ENV+=("WLR_DRM_NO_ATOMIC=$WLR_DRM_NO_ATOMIC_SELECTED")
    log "Using Intel i915 DRM atomic workaround: WLR_DRM_NO_ATOMIC=$WLR_DRM_NO_ATOMIC_SELECTED"
fi
log "Starting sway..."
sudo -u "$BOARD_USER" env \
    HOME="$BOARD_HOME" PATH="$PATH" XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" \
    env -u WAYLAND_DISPLAY \
    WLR_BACKENDS="${WLR_BACKENDS:-drm,libinput}" \
    "${SWAY_RENDERER_ENV[@]}" \
    sway -c "$SWAY_CONFIG_DIR/config" \
    >> "$LOG" 2>&1 &
SWAY_PID=$!
log "Sway PID=$SWAY_PID"

# Wait for the compositor socket selected by Sway; never hardcode wayland-0.
log "Waiting for Wayland socket in $XDG_RUNTIME_DIR..."
WAYLAND_DISPLAY_SOCK=""
for i in $(seq 1 30); do
    for sock in "$XDG_RUNTIME_DIR"/wayland-*; do
        [ -S "$sock" ] && WAYLAND_DISPLAY_SOCK="$sock" && break 2
    done
    sleep 0.5
done
if [ -z "$WAYLAND_DISPLAY_SOCK" ]; then
    log "ERROR: no Wayland socket found"
    exit 1
fi
WAYLAND_DISPLAY="$(basename "$WAYLAND_DISPLAY_SOCK")"
log "Wayland socket: $WAYLAND_DISPLAY"

# The Wayland socket can exist briefly before Sway is accepting IPC. Probe a
# live Sway socket before launching Chromium; otherwise a DPMS wake/restart can
# race the browser into "Connection refused" and leave only the compositor.
LIVE_SWAYSOCK=""
for i in $(seq 1 40); do
    for sock in "$XDG_RUNTIME_DIR"/sway-ipc.*.sock; do
        [ -S "$sock" ] || continue
        if sudo -u "$BOARD_USER" env XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" SWAYSOCK="$sock" \
            swaymsg -t get_version >/dev/null 2>&1; then
            LIVE_SWAYSOCK="$sock"
            break 2
        fi
    done
    sleep 0.25
done
if [ -z "$LIVE_SWAYSOCK" ]; then
    log "ERROR: Sway IPC was not ready"
    exit 1
fi
log "Sway IPC ready: $LIVE_SWAYSOCK"

# Start one fullscreen Chromium window per display. Each Chromium gets a unique
# app_id so Sway can place it on the matching physical connector.
while IFS='|' read -r idx connector port; do
    [ -n "$idx" ] || continue
    LIVE_READY=0
    for i in $(seq 1 40); do
        if curl -fsS --max-time 2 "http://127.0.0.1:${port}/" | head -c 65537 | \
            python3 -c 'import sys; data=sys.stdin.buffer.read(65537); raise SystemExit(0 if (b"Screentra Cast Display" in data or b"Connecting to live player" in data) else 1)'; then
            LIVE_READY=1
            break
        fi
        sleep 0.5
    done
    # Always open the local renderer. It performs the client-credential
    # capability exchange before redirecting Chromium to the live server;
    # launching /player.html directly would bypass that exchange.
    BROWSER_URL="http://127.0.0.1:${port}/"
    CHROMIUM_USER_DATA="${XDG_RUNTIME_DIR}/chromium-display-${idx}"
    mkdir -p "$CHROMIUM_USER_DATA" "$BOARD_HOME/.config/chromium/Crash Reports"
    chown -R "$BOARD_USER:$BOARD_USER" "$CHROMIUM_USER_DATA" "$BOARD_HOME/.config/chromium"
    chmod 700 "$CHROMIUM_USER_DATA"
    log "Starting Chromium display $idx on $connector (port $port, url $BROWSER_URL)..."
    GPU_ENV_ARGS=()
    GPU_CHROMIUM_ARGS=()
    if [ "${SCREENTRA_GPU_ACCEL:-0}" = "1" ]; then
        # Keep GPU selection hardware-neutral. The active DRM device and VA-API
        # driver vary by client (for example Intel iHD versus AMD radeonsi),
        # so only pass an explicit override when the client unit supplies one.
        if [ -n "${SCREENTRA_DRI_PRIME:-}" ]; then
            GPU_ENV_ARGS+=("DRI_PRIME=${SCREENTRA_DRI_PRIME}")
        fi
        if [ -n "${SCREENTRA_LIBVA_DRIVER_NAME:-}" ]; then
            GPU_ENV_ARGS+=("LIBVA_DRIVER_NAME=${SCREENTRA_LIBVA_DRIVER_NAME}")
        fi
        if [ -n "${SCREENTRA_LIBVA_DRIVERS_PATH:-}" ]; then
            GPU_ENV_ARGS+=("LIBVA_DRIVERS_PATH=${SCREENTRA_LIBVA_DRIVERS_PATH}")
        fi
        GPU_CHROMIUM_ARGS=(
            --use-gl=egl
            --use-angle=gl
            --ignore-gpu-blocklist
            --enable-gpu-rasterization
            --enable-zero-copy
            --enable-native-gpu-memory-buffers
            --enable-accelerated-2d-canvas
            --enable-features=UseOzonePlatform,VaapiVideoDecoder,VaapiVideoEncoder
        )
        log "Chromium GPU acceleration enabled for display $idx (driver selection: automatic or explicit client override)"
    fi
    sudo -u "$BOARD_USER" env \
        SCREENTRA_GPU_ACCEL="${SCREENTRA_GPU_ACCEL:-0}" \
        "${GPU_ENV_ARGS[@]}" \
        HOME="$BOARD_HOME" XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" \
        WAYLAND_DISPLAY="$WAYLAND_DISPLAY" \
        chromium \
        "${GPU_CHROMIUM_ARGS[@]}" \
        --class="screentra-cast-display-${idx}" \
        --ozone-platform=wayland --hide-cursor --ash-hide-cursor \
        --app="$BROWSER_URL" --kiosk --start-fullscreen \
        --no-first-run --disable-infobars --disable-session-crashed-bubble \
        --enable-logging=stderr --log-level=1 --v=0 --disable-features=TranslateUI \
        --autoplay-policy=no-user-gesture-required --check-for-update-interval=31536000 \
        --disable-dev-shm-usage --disable-crash-reporter --disable-breakpad \
        --user-data-dir="$CHROMIUM_USER_DATA" \
        >> "$LOG" 2>&1 &
    BROWSER_WRAPPER_PID="$!"
    BROWSER_PIDS+=("$BROWSER_WRAPPER_PID")

    # Chromium app-mode uses a shared Wayland app_id, so app_id-based Sway
    # rules cannot distinguish the two windows. Route the concrete Chromium
    # PID after creation; this keeps DP-1 and HDMI-A-1 independent and makes
    # fullscreen deterministic on every restart.
    CHROMIUM_PID=""
    for i in $(seq 1 20); do
        CHROMIUM_PID="$( (pgrep -P "$BROWSER_WRAPPER_PID" -f '/usr/lib/chromium/chromium|/opt/google/chrome/chrome|chromium-browser' || true) | python3 -c 'import sys; print(next((x.strip() for x in sys.stdin if x.strip()), ""))' )"
        [ -n "$CHROMIUM_PID" ] && break
        sleep 0.25
    done
    if [ -n "$CHROMIUM_PID" ]; then
        ROUTED=0
        for attempt in $(seq 1 20); do
            SWAYSOCK_PATH=""
            for sock in "$XDG_RUNTIME_DIR"/sway-ipc.*.sock; do
                [ -S "$sock" ] || continue
                if sudo -u "$BOARD_USER" env XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" SWAYSOCK="$sock" \
                    swaymsg -t get_version >/dev/null 2>&1; then
                    SWAYSOCK_PATH="$sock"
                    break
                fi
            done
            if [ -n "$SWAYSOCK_PATH" ]; then
                if sudo -u "$BOARD_USER" env XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" SWAYSOCK="$SWAYSOCK_PATH" \
                    swaymsg "[pid=$CHROMIUM_PID] move container to output $connector" >/dev/null 2>&1; then
                    log "Routing Chromium PID $CHROMIUM_PID to $connector"
                    if ! sudo -u "$BOARD_USER" env XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" SWAYSOCK="$SWAYSOCK_PATH" \
                        swaymsg "[pid=$CHROMIUM_PID] fullscreen enable" >/dev/null 2>&1; then
                        log "WARNING: failed to fullscreen Chromium PID $CHROMIUM_PID"
                    fi
                    sudo -u "$BOARD_USER" env XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" SWAYSOCK="$SWAYSOCK_PATH" \
                        swaymsg "[pid=$CHROMIUM_PID] border none" >/dev/null 2>&1 || true
                    ROUTED=1
                    break
                fi
            fi
            sleep 0.25
        done
        if [ "$ROUTED" -ne 1 ]; then
            log "WARNING: timed out routing Chromium PID $CHROMIUM_PID to $connector"
        fi
    fi
done <<< "$DISPLAY_SPEC"

# If Sway exits, let systemd restart the complete stack. This also cleans up
# both browser windows and all per-display renderer processes.
wait "$SWAY_PID"
exit $?

SH_KIOSK
chmod +x "$KIOSK_LAUNCHER"
ln -sf "$KIOSK_LAUNCHER" "$BIN_DIR/screentra-kiosk-launcher"

install_screentra_cast_service
install_kiosk_control_units

cat > "$SERVICE" <<EOF
[Unit]
Description=Screentra Cast Player Heartbeat Client
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart="$HEARTBEAT" --server "$SERVER_URL" --interval "$INTERVAL" --client-id "$CLIENT_ID" --name "$CLIENT_NAME" --role "$ROLE" --version "$VERSION"
ExecStartPost=-systemctl --user start $ACTOR_SERVICE_NAME
Restart=always
RestartSec=5
Environment=PYTHONUNBUFFERED=1

[Install]
WantedBy=default.target
EOF

cat > "$RENDER_SERVICE" <<EOF
[Unit]
Description=Screentra Cast Cached Player Renderer (display %i)
After=network-online.target screentra-client-heartbeat.service
Wants=network-online.target

[Service]
Type=simple
NoNewPrivileges=yes
PrivateTmp=yes
ProtectSystem=full
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
ProtectKernelLogs=yes
RestrictSUIDSGID=yes
LockPersonality=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
ExecStart=$RENDERER --host 127.0.0.1 --cache-dir $INSTALL_DIR/cache
Environment=RIPLEY_DISPLAY_INDEX=%i
Environment=RIPLEY_RENDER_BASE_PORT=3900
Environment=RIPLEY_CURSOR_HIDE_SECS=__RIPLEY_CURSOR_HIDE_SECS__
Restart=always
RestartSec=5
Environment=PYTHONUNBUFFERED=1

[Install]
WantedBy=default.target
EOF
# Default the cursor auto-hide delay to 3.5s. The operator can override
# at runtime by editing this Environment= line and reloading the renderer.
sed -i "s|__RIPLEY_CURSOR_HIDE_SECS__|3.5|g" "$RENDER_SERVICE" 2>/dev/null || true

cat > "$KIOSK_SERVICE" <<EOF
[Unit]
Description=Screentra Cast Fullscreen Kiosk Browser (display %i)
After=screentra-client-renderer@%i.service
Wants=screentra-client-renderer@%i.service

[Service]
Type=simple
NoNewPrivileges=yes
PrivateTmp=yes
ProtectSystem=full
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
ProtectKernelLogs=yes
RestrictSUIDSGID=yes
LockPersonality=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
ExecStart=$KIOSK_LAUNCHER
Restart=on-failure
RestartSec=5
# Wayland-first kiosk environment. The launcher picks /Wayland or
# falls back to X11 if the box already has a DISPLAY set.
Environment=RIPLEY_PLAYER_URL=http://127.0.0.1:3900/
Environment=RIPLEY_DISPLAY_INDEX=%i
Environment=RIPLEY_RENDER_BASE_PORT=3900
# Do NOT force WAYLAND_DISPLAY here. The launcher auto-detects an existing
# Wayland socket or starts ; forcing wayland-0 on a headless/tty session
# makes Chromium restart-loop instead of clean-skipping.
Environment=XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/%U}

[Install]
WantedBy=default.target
EOF

cat > "$ACTOR_SERVICE_FILE" <<EOF
[Unit]
Description=Screentra Cast player command actor
After=network-online.target

[Service]
Type=oneshot
NoNewPrivileges=yes
PrivateTmp=yes
ProtectSystem=full
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
ProtectKernelLogs=yes
RestrictSUIDSGID=yes
LockPersonality=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
Environment=RIPLEY_PENDING_FILE=$INSTALL_DIR/cache/pending-command.json
Environment=RIPLEY_RESULT_FILE=$INSTALL_DIR/cache/command-result.json
Environment=SCREENTRA_SERVER_URL=$SERVER_URL
Environment=RIPLEY_CA_CERT=$INSTALL_DIR/screentra-cast-signage-ca.crt
Environment=RIPLEY_CLIENT_AUTH_TOKEN_FILE=$INSTALL_DIR/client-auth-token
Environment=RIPLEY_CLIENT_ID=$CLIENT_ID
Environment=RIPLEY_CLIENT_CACHE_DIR=$INSTALL_DIR/cache
ExecStart="$ACTOR" --pending-file "$INSTALL_DIR/cache/pending-command.json" --result-file "$INSTALL_DIR/cache/command-result.json" --server "$SERVER_URL" --client-id "$CLIENT_ID" --cache-dir "$INSTALL_DIR/cache"

[Install]
WantedBy=default.target
EOF

# SSH/root installs do not have a usable systemd --user bus. Run the
# heartbeat as a system service under the appliance user so online status,
# config refresh, and reconnect recovery survive reboot.
BOARD_USER="${SCREENTRA_BOARD_USER:-board}"
BOARD_HOME="$(getent passwd "$BOARD_USER" | cut -d: -f6)"
: "${BOARD_HOME:=/home/$BOARD_USER}"
SYSTEM_HEARTBEAT_UNIT="/etc/systemd/system/screentra-client-heartbeat.service"
run_privileged tee "$SYSTEM_HEARTBEAT_UNIT" >/dev/null <<EOF_SYSTEM_HEARTBEAT
[Unit]
Description=Screentra Cast Player Heartbeat Client
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=$BOARD_USER
Group=$BOARD_USER
NoNewPrivileges=yes
PrivateTmp=yes
ProtectSystem=full
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
ProtectKernelLogs=yes
RestrictSUIDSGID=yes
LockPersonality=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
WorkingDirectory=$INSTALL_DIR
Environment=HOME=$BOARD_HOME
Environment=RIPLEY_CLIENT_DIR=$INSTALL_DIR
Environment=RIPLEY_CA_CERT=$INSTALL_DIR/screentra-cast-signage-ca.crt
Environment=PYTHONUNBUFFERED=1
ExecStart=$HEARTBEAT --server "$SERVER_URL" --interval "$INTERVAL" --client-id "$CLIENT_ID" --name "$CLIENT_NAME" --role "$ROLE" --version "$VERSION"
Restart=always
RestartSec=5

[Install]
WantedBy=multi-user.target
EOF_SYSTEM_HEARTBEAT
run_privileged systemctl daemon-reload
run_privileged systemctl enable screentra-client-heartbeat.service
run_privileged systemctl restart screentra-client-heartbeat.service

SYSTEM_ACTOR_UNIT="/etc/systemd/system/screentra-client-actor.service"
run_privileged tee "$SYSTEM_ACTOR_UNIT" >/dev/null <<EOF_SYSTEM_ACTOR
[Unit]
Description=Screentra Cast Player Command Actor
After=network-online.target screentra-client-heartbeat.service

[Service]
Type=simple
User=$BOARD_USER
Group=$BOARD_USER
# The actor executes a narrowly allowlisted set of root-owned display/kiosk
# operations through sudo. no_new_privs prevents sudo from elevating and leaves
# the renderer suspended after a scheduled display-power transition.
NoNewPrivileges=no
PrivateTmp=yes
ProtectSystem=full
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
ProtectKernelLogs=yes
RestrictSUIDSGID=yes
LockPersonality=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
WorkingDirectory=$INSTALL_DIR
Environment=HOME=$BOARD_HOME
Environment=RIPLEY_PENDING_FILE=$INSTALL_DIR/cache/pending-command.json
Environment=RIPLEY_RESULT_FILE=$INSTALL_DIR/cache/command-result.json
Environment=RIPLEY_SERVER_URL=$SERVER_URL
Environment=RIPLEY_CLIENT_ID=$CLIENT_ID
Environment=RIPLEY_CLIENT_CACHE_DIR=$INSTALL_DIR/cache
Environment=RIPLEY_CA_CERT=$INSTALL_DIR/screentra-cast-signage-ca.crt
Environment=RIPLEY_CLIENT_AUTH_TOKEN_FILE=$INSTALL_DIR/client-auth-token
Environment=PYTHONUNBUFFERED=1
ExecStart=$ACTOR --pending-file $INSTALL_DIR/cache/pending-command.json --result-file $INSTALL_DIR/cache/command-result.json --server "$SERVER_URL" --client-id "$CLIENT_ID" --cache-dir $INSTALL_DIR/cache --watch
Restart=always
RestartSec=2

[Install]
WantedBy=multi-user.target
EOF_SYSTEM_ACTOR

# Remove the retired local admin dashboard from upgrades as well as fresh installs.
run_privileged systemctl disable --now screentra-client-admin.service >/dev/null 2>&1 || true
run_privileged rm -f /etc/systemd/system/screentra-client-admin.service
run_privileged systemctl daemon-reload
run_privileged systemctl enable screentra-client-actor.service
run_privileged systemctl restart screentra-client-actor.service

# Final ownership pass: generated helpers and service metadata must be
# readable by the appliance runtime user.
run_privileged chown -R "${SCREENTRA_BOARD_USER:-board}:${SCREENTRA_BOARD_USER:-board}" "$INSTALL_DIR"

# Display governance now that the script is on disk.
if [ -x "$DISPLAY_GOVERNANCE" ]; then
    python3 "$DISPLAY_GOVERNANCE" --config-dir "$INSTALL_DIR" || \
        echo "warning: display-governance failed (non-fatal)"
fi

if command -v systemctl >/dev/null 2>&1; then
  # Best-effort: install Wayland kiosk deps before preflight so a fresh
  # Debian/minimal install does not report a false "no display session" blocker.
  if ( command -v apt-get >/dev/null 2>&1 || command -v apt >/dev/null 2>&1 ); then
    NEED=()
    command -v sway >/dev/null 2>&1 || NEED+=("sway")
    command -v wlr-randr >/dev/null 2>&1 || NEED+=("wlr-randr")
    command -v bluetoothctl >/dev/null 2>&1 || NEED+=("bluez")
    command -v wpctl >/dev/null 2>&1 || NEED+=("pipewire" "wireplumber" "libspa-0.2-bluetooth")
    command -v wlrctl >/dev/null 2>&1 || NEED+=("wlrctl")
    command -v grim >/dev/null 2>&1 || NEED+=("grim")
    command -v chromium >/dev/null 2>&1 || command -v chromium-browser >/dev/null 2>&1 || command -v google-chrome >/dev/null 2>&1 || NEED+=("chromium")
    if [ "${#NEED[@]}" -gt 0 ]; then
      echo "Installing missing  kiosk deps: ${NEED[*]}"
      if command -v sudo >/dev/null 2>&1; then SUDO=sudo; else SUDO=""; fi
      $SUDO apt-get update -y >/dev/null 2>&1 || true
      $SUDO apt-get install -y --no-install-recommends "${NEED[@]}" >/dev/null 2>&1 || true
    fi
  fi

  # Preflight is run AFTER /run/user/UID is created and the seat services
  # are started. See the end of the seat-service block below. systemd-logind
  # creates this on first TTY login, but an SSH-only install won't trigger
  # that. Create it manually so the  seat service can write its
  # wayland-0 socket even before the user has logged in to a TTY.
  UID_NUM="$(id -u)"
  if [ ! -d "/run/user/$UID_NUM" ]; then
      if run_privileged install -d -o "$USER" -g "$USER" -m 700 "/run/user/$UID_NUM" 2>/dev/null; then
          echo "Created /run/user/$UID_NUM for Wayland sockets."
      else
          echo "WARNING: could not create /run/user/$UID_NUM;  seat service may fail to start."
      fi
  fi

  # Now safe to run preflight — the system-level seat services are started
  # (or deliberately skipped) and /run/user/UID exists.
  "$PREFLIGHT" || true
  echo "preflight ran"

  systemctl --user daemon-reload || true
  systemctl --user enable screentra-client-heartbeat.service || true
  systemctl --user enable screentra-client-actor.service || true
  # Start renderer/browser services for the governed active count. The
  # display-governance config defaults to the detected enabled connectors, but
  # the local/server admin pages can cap it. Display 0 is served by the system
  #  startup hook; display 1+ are user browser services on wayland-0.
  DISPLAY_COUNT="$(python3 - "$INSTALL_DIR/config.json" <<'PY_DETECT'
import json, sys
from pathlib import Path
try:
    path = Path(sys.argv[1])
    with path.open('rb') as stream:
        raw = stream.read((1 << 20) + 1)
    if len(raw) > (1 << 20):
        raise ValueError('config too large')
    cfg=json.loads(raw.decode('utf-8'))
except Exception:
    cfg={}
installer=max(int(cfg.get('installer_detected_max_displays') or 1),1)
override=cfg.get('max_displays')
try:
    active=min(max(int(override),1),installer) if override is not None else installer
except Exception:
    active=installer
print(max(1,min(active,4)))
PY_DETECT
)"
  echo "Active display count $DISPLAY_COUNT; enabling renderer(s) and secondary kiosk browser(s)"
  i=0
  while [ "$i" -lt "$DISPLAY_COUNT" ]; do
    systemctl --user enable "screentra-client-renderer@${i}.service" || true
    systemctl --user restart "screentra-client-renderer@${i}.service" || true
    if [ "$i" = "0" ] && [ "${LABWC_SYSTEM_INSTALLED:-0}" = "1" ]; then
      systemctl --user disable "screentra-kiosk-browser@${i}.service" >/dev/null 2>&1 || true
      systemctl --user stop "screentra-kiosk-browser@${i}.service" >/dev/null 2>&1 || true
    else
      systemctl --user enable "screentra-kiosk-browser@${i}.service" || true
      systemctl --user restart "screentra-kiosk-browser@${i}.service" || true
    fi
    i=$((i + 1))
  done
  systemctl --user restart screentra-client-heartbeat.service || true
fi

# display-governance and the final heartbeat may create/update config files;
# leave the complete appliance tree owned by the runtime user.
run_privileged chown -R "${SCREENTRA_BOARD_USER:-board}:${SCREENTRA_BOARD_USER:-board}" "$INSTALL_DIR"

"$HEARTBEAT" --once --server "$SERVER_URL" --client-id "$CLIENT_ID" --name "$CLIENT_NAME" --role "$ROLE" --version "$VERSION"

echo "Screentra player client installed."
echo "Server: $SERVER_URL"
echo "Client ID: $CLIENT_ID"
echo "Service: screentra-client-heartbeat.service"

echo "Renderer: http://127.0.0.1:3900/"
echo "Kiosk browser service: screentra-kiosk-browser@0.service"
echo "Preferred display service: screentra-cast-kiosk@.service"
echo "Helpers: screentra-client-preflight, screentra-client-status, screentra-client-heartbeat, screentra-client-renderer, screentra-client-actor, screentra-kiosk-launcher"

# ----------------------------------------------------------------------
# Final verification: run a small probe script that confirms the
# install is actually healthy, not just 'every command returned 0'.
# Reports PASS/FAIL for the things that actually matter.
# ----------------------------------------------------------------------
echo
echo "==== Final install verification ===="
"$INSTALL_DIR/screentra-client-preflight.py" || true
echo "==== End final verification ===="

if is_ssh_session; then
    cat <<SSH_DONE
----------------------------------------------------------------------
SSH install complete.

The renderer + heartbeat + actor + user services are running. The client
is now visible in the editor's Connected Clients page.

The system-level  seat service(s) have been enabled and started.
If the service is healthy, the kiosk should already be on screen (or
will appear within a few seconds on the next free TTY, typically tty7).

If the kiosk is NOT on screen after 10 seconds, check:

  sudo journalctl -u screentra-cast-kiosk@0.service -n 20 --no-pager
  who          # see which TTY is active

Common fixes:
  - Walk to the box, press Ctrl+Alt+F7, log in as $USER.
  - If the seat service is in a crash loop, the renderer is still
    serving the cached page at http://127.0.0.1:3900/ — you can verify
    the install was successful from the editor regardless.
----------------------------------------------------------------------
SSH_DONE
fi
