#!/usr/bin/env bash
# Screentra Cast Server Installer — signed HTTPS release only.
# Requires root and an explicit SCREENTRA_CAST_RELEASE_BASE_URL.
set -eo pipefail

BOARD_USER="${BOARD_USER:-board}"
BOARD_HOME="${BOARD_HOME:-/home/board}"
BOARD_INSTALL_DIR="${BOARD_INSTALL_DIR:-/home/board/server}"
BOARD_DATA_DIR="${BOARD_DATA_DIR:-/home/board/data}"
BOARD_LISTEN_ADDR="${BOARD_LISTEN_ADDR:-0.0.0.0:3000}"
POSTGRES_DB="${SCREENTRA_CAST_POSTGRES_DB:-screentra_cast}"
LOCAL_HOSTNAME="${SCREENTRA_CAST_LOCAL_HOSTNAME:-screentra-cast.home.arpa}"
FRESH_INSTALL="false"
ADMIN_PASSWORD="${ADMIN_PASSWORD:-}"

BIN="$BOARD_INSTALL_DIR/screentra-cast-server"
ENV_FILE="$BOARD_INSTALL_DIR/server.env"
CERT_DIR="$BOARD_INSTALL_DIR/certs"
LOG_DIR="$BOARD_DATA_DIR/logs"
LOG_FILE="$LOG_DIR/screentra-cast.log"
SERVICE_NAME="screentra-cast-server.service"
TMP="$BOARD_HOME/tmp"
TARGET_HOST="${SCREENTRA_CAST_TARGET_HOST:-$LOCAL_HOSTNAME}"
case "$TARGET_HOST" in
    ''|*[!a-zA-Z0-9.-]*) printf '%s\n' 'FATAL: SCREENTRA_CAST_TARGET_HOST must contain only hostname or IPv4 characters.' >&2; exit 1 ;;
esac
RELEASE_BASE_URL="${SCREENTRA_CAST_RELEASE_BASE_URL:-}"
case "$RELEASE_BASE_URL" in
    https://*/*) RELEASE_BASE_URL="${RELEASE_BASE_URL%/}" ;;
    *) printf '%s\n' 'FATAL: SCREENTRA_CAST_RELEASE_BASE_URL must be an explicit HTTPS release URL.' >&2; exit 1 ;;
esac
RELEASE_BINARY_NAME="screentra-cast-server-amd64"
SERVER_URL="$RELEASE_BASE_URL/$RELEASE_BINARY_NAME"
STATIC_URL="$RELEASE_BASE_URL/screentra-cast-static.tar.gz"
INSTALLERS_URL="$RELEASE_BASE_URL/screentra-cast-installers.tar.gz"
CHECKSUMS_URL="$RELEASE_BASE_URL/SHA256SUMS"
UPDATE_BUNDLE_URL="$RELEASE_BASE_URL/screentra-cast-server-update.tar.gz"
# Fresh-install steps (database, TLS, schema) stay pending until the schema step succeeds, so a rerun after a
# failure repeats them (they are idempotent) instead of treating the half-installed server as an upgrade.
FRESH_MARKER="$BOARD_INSTALL_DIR/.fresh-install-pending"
UPDATE_PUBKEY_DIR="/etc/screentra-cast"
UPDATE_PUBKEY_FILE="$UPDATE_PUBKEY_DIR/server-update-signing.pub"
# Pinned server-update signing key (same as static/install/screentra-cast-server-update.pub in the release).
PINNED_SERVER_UPDATE_PUBKEY='-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEA7jmRx4qkRZz/wtAx7w7/ObCEf513ihzAqFxz1Pv4vBU=
-----END PUBLIC KEY-----'

log() { printf '[screentra-cast-installer] %s\n' "$*"; }

if [ "$(id -u)" -ne 0 ]; then
    log 'FATAL: the release installer must run as root.'
    exit 1
fi
for required in curl python3 sha256sum; do
    command -v "$required" >/dev/null 2>&1 || { log "FATAL: required command is missing: $required"; exit 1; }
done

_dl() {
    local url=$1 dest=$2
    case "$url" in https://*) ;; *) log "FATAL: refusing non-HTTPS download"; exit 1 ;; esac
    curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
        --connect-timeout 10 --max-time 120 --output "$dest" "$url"
}

verify_release_asset() {
    # Capture the whole sha256sum output first: piping it into `grep -q` let grep exit early, and with
    # pipefail the resulting SIGPIPE on sha256sum failed the check on reruns with stale files in $TMP.
    local asset=$1 results
    results="$(cd "$TMP" && sha256sum -c "$CHECKSUMS_FILE" --ignore-missing 2>/dev/null || true)"
    printf '%s\n' "$results" | grep -Fx "$asset: OK" >/dev/null || {
        log "FATAL: SHA-256 verification failed for $asset"
        exit 1
    }
    log "SHA-256 verified: $asset"
}

provision_update_pubkey() {
    mkdir -p "$UPDATE_PUBKEY_DIR"
    chmod 0755 "$UPDATE_PUBKEY_DIR"
    if [ -s "$UPDATE_PUBKEY_FILE" ] && ! cmp -s <(printf '%s\n' "$PINNED_SERVER_UPDATE_PUBKEY") "$UPDATE_PUBKEY_FILE"; then
        log "Keeping the existing $UPDATE_PUBKEY_FILE (differs from the installer's pinned key)."
    else
        printf '%s\n' "$PINNED_SERVER_UPDATE_PUBKEY" > "$UPDATE_PUBKEY_FILE"
        chmod 0644 "$UPDATE_PUBKEY_FILE"
        log "Server update signing key provisioned: $UPDATE_PUBKEY_FILE"
    fi
}

# Install binary, static files, add-on helpers and add-on seed from the signed server update bundle (the asset
# the release workflow publishes).  The manifest signature is checked against the pinned key, then every
# component against the SHA-256 the signed manifest records.
install_from_update_bundle() {
    local bundle="$TMP/screentra-cast-server-update.tar.gz" extract="$TMP/update-bundle"
    command -v openssl >/dev/null 2>&1 || { log "FATAL: openssl is required to verify the update bundle."; exit 1; }
    rm -rf "$extract"
    mkdir -p "$extract"
    python3 - "$bundle" "$extract" <<'PY'
import pathlib, sys, tarfile
archive, target = map(pathlib.Path, sys.argv[1:])
with tarfile.open(archive, 'r:gz') as tf:
    members = tf.getmembers()
    for m in members:
        p = pathlib.PurePosixPath(m.name)
        if p.is_absolute() or '..' in p.parts or not (m.isfile() or m.isdir()):
            raise SystemExit(f'unsafe update bundle member: {m.name}')
    for m in members:
        out = target.joinpath(*pathlib.PurePosixPath(m.name).parts)
        if m.isdir():
            out.mkdir(parents=True, exist_ok=True); continue
        out.parent.mkdir(parents=True, exist_ok=True)
        with tf.extractfile(m) as src, out.open('wb') as dst:
            dst.write(src.read())
        out.chmod(m.mode & 0o777)
PY
    local root
    root="$(find "$extract" -mindepth 1 -maxdepth 1 -type d -print -quit)"
    [ -n "$root" ] && [ -f "$root/manifest.json" ] && [ -f "$root/manifest.sig" ] || { log "FATAL: update bundle has no manifest."; exit 1; }
    openssl pkeyutl -verify -rawin -pubin -inkey "$UPDATE_PUBKEY_FILE" \
        -sigfile "$root/manifest.sig" -in "$root/manifest.json" >/dev/null 2>&1 || {
        log "FATAL: update bundle manifest signature does not verify against $UPDATE_PUBKEY_FILE"
        exit 1
    }
    log "Update bundle manifest signature verified."
    python3 - "$root" <<'PY'
import hashlib, json, os, sys
root = sys.argv[1]
m = json.load(open(os.path.join(root, 'manifest.json')))
def fsha(p):
    h = hashlib.sha256()
    with open(p, 'rb') as f:
        for b in iter(lambda: f.read(65536), b''): h.update(b)
    return h.hexdigest()
def dsha(d):  # same canonical form as the server's sha256_of_directory
    files = []
    for dp, dns, fns in os.walk(d):
        for fn in fns:
            a = os.path.join(dp, fn)
            if os.path.isfile(a) and not os.path.islink(a):
                files.append((os.path.relpath(a, d).replace(os.sep, '/'), a))
    files.sort(key=lambda x: x[0].encode())
    h = hashlib.sha256()
    for rel, a in files:
        h.update(rel.encode()); h.update(b'\0')
        with open(a, 'rb') as f: h.update(f.read())
        h.update(b'\0')
    return h.hexdigest()
def need(cond, msg):
    if not cond: raise SystemExit('FATAL: ' + msg)
need(fsha(os.path.join(root, 'signage')) == m['binary_sha256'], 'binary SHA-256 mismatch')
need(dsha(os.path.join(root, 'static')) == m['static_sha256'], 'static SHA-256 mismatch')
if m.get('has_addon_seed'):
    need(dsha(os.path.join(root, 'addon-seed')) == m.get('addon_seed_sha256'), 'add-on seed SHA-256 mismatch')
allowed = {'screentra-addon-host', 'screentra-addon-launch'}
for name, want in (m.get('helpers') or {}).items():
    need(name in allowed, 'unknown helper ' + name)
    need(fsha(os.path.join(root, 'helpers', name)) == want, 'helper SHA-256 mismatch: ' + name)
print('verified', m.get('version'))
PY
    log "Update bundle contents verified against the signed manifest."
    install -o "$BOARD_USER" -g "$BOARD_USER" -m 0755 "$root/signage" "$BIN.new"
    mv -f "$BIN.new" "$BIN"
    log "Binary installed: $BIN"
    local h
    for h in screentra-addon-host screentra-addon-launch; do
        if [ -f "$root/helpers/$h" ]; then
            install -o "$BOARD_USER" -g "$BOARD_USER" -m 0755 "$root/helpers/$h" "$BOARD_INSTALL_DIR/$h.new"
            mv -f "$BOARD_INSTALL_DIR/$h.new" "$BOARD_INSTALL_DIR/$h"
            log "Add-on helper installed: $BOARD_INSTALL_DIR/$h"
        fi
    done
    if [ ! -f "$root/helpers/screentra-addon-host" ]; then
        log "WARNING: this release has no add-on provider helper; weather/traffic data will not refresh."
    fi
    if [ -d "$root/addon-seed" ]; then
        rm -rf "$BOARD_INSTALL_DIR/addon-seed.next"
        cp -a "$root/addon-seed" "$BOARD_INSTALL_DIR/addon-seed.next"
        rm -rf "$BOARD_INSTALL_DIR/addon-seed"
        mv "$BOARD_INSTALL_DIR/addon-seed.next" "$BOARD_INSTALL_DIR/addon-seed"
        chown -R "$BOARD_USER:$BOARD_USER" "$BOARD_INSTALL_DIR/addon-seed"
        log "First-party add-on packages installed: $BOARD_INSTALL_DIR/addon-seed"
    fi
    mkdir -p "$BOARD_INSTALL_DIR/static"
    cp -a "$root/static/." "$BOARD_INSTALL_DIR/static/"
    chown -R "$BOARD_USER:$BOARD_USER" "$BOARD_INSTALL_DIR/static/"
    [ -d "$BOARD_INSTALL_DIR/static/js" ] || { log "FATAL: update bundle did not produce static/js/."; exit 1; }
    rm -rf "$extract"
    log "Static files installed OK."
}

# ── PostgreSQL provisioning ───────────────────────────────────────────────────
require_postgres_identifier() {
    case "$1" in
        ''|[0-9]*|*[!a-zA-Z0-9_]* )
            log "FATAL: PostgreSQL identifier '$1' is invalid. Use letters, numbers, and underscores; do not start with a number."
            exit 1
            ;;
    esac
}

ensure_postgresql() {
    if ! command -v psql >/dev/null 2>&1 || ! id postgres >/dev/null 2>&1 || ! command -v openssl >/dev/null 2>&1; then
        if ! command -v apt-get >/dev/null 2>&1; then
            log "FATAL: Fresh PostgreSQL installs currently require Debian/Ubuntu apt-get."
            exit 1
        fi
        log "Installing PostgreSQL..."
        DEBIAN_FRONTEND=noninteractive apt-get update -qq
        DEBIAN_FRONTEND=noninteractive apt-get install -y -qq postgresql postgresql-client openssl
    fi
    if command -v systemctl >/dev/null 2>&1; then
        systemctl enable --now postgresql
    else
        log "FATAL: systemctl is required to start PostgreSQL on a server install."
        exit 1
    fi
    if command -v pg_isready >/dev/null 2>&1 && ! pg_isready -q; then
        log "FATAL: PostgreSQL service did not become ready."
        exit 1
    fi
}

provision_postgresql() {
    require_postgres_identifier "$BOARD_USER"
    require_postgres_identifier "$POSTGRES_DB"
    ensure_postgresql

    if ! runuser -u postgres -- psql -Atqc "SELECT 1 FROM pg_roles WHERE rolname='$BOARD_USER'" | grep -qx '1'; then
        log "Creating PostgreSQL role '$BOARD_USER'..."
        runuser -u postgres -- psql -v ON_ERROR_STOP=1 -c "CREATE ROLE \"$BOARD_USER\" LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE;" >/dev/null
    fi

    if ! runuser -u postgres -- psql -Atqc "SELECT 1 FROM pg_database WHERE datname='$POSTGRES_DB'" | grep -qx '1'; then
        log "Creating PostgreSQL database '$POSTGRES_DB'..."
        runuser -u postgres -- createdb --owner="$BOARD_USER" "$POSTGRES_DB"
    fi

    runuser -u postgres -- psql -v ON_ERROR_STOP=1 -d "$POSTGRES_DB" \
        -c "GRANT ALL ON SCHEMA public TO \"$BOARD_USER\";" >/dev/null
    log "PostgreSQL is ready: local peer-authenticated database '$POSTGRES_DB'."
}

ensure_share_tools() {
    if command -v mount.cifs >/dev/null 2>&1 && command -v mount.nfs >/dev/null 2>&1; then
        log "SMB/NFS mount tools already installed."
        return 0
    fi
    if ! command -v apt-get >/dev/null 2>&1; then
        log "FATAL: dashboard-managed SMB/NFS shares require apt-get with cifs-utils and nfs-common."
        exit 1
    fi
    log "Installing SMB/NFS mount tools..."
    DEBIAN_FRONTEND=noninteractive apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y -qq cifs-utils nfs-common
}

ensure_ffmpeg() {
    if command -v ffmpeg >/dev/null 2>&1; then
        log "FFmpeg already installed: $(command -v ffmpeg)"
        return 0
    fi
    if ! command -v apt-get >/dev/null 2>&1; then
        log "FATAL: FFmpeg is required by the server runtime, but apt-get is unavailable."
        exit 1
    fi
    log "Installing FFmpeg server runtime dependency..."
    DEBIAN_FRONTEND=noninteractive apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y -qq ffmpeg
}

provision_local_tls() {
    case "$LOCAL_HOSTNAME" in
        ''|*[!a-zA-Z0-9.-]*)
            log "FATAL: SCREENTRA_CAST_LOCAL_HOSTNAME must contain only DNS hostname characters."
            exit 1
            ;;
    esac

    local ca_key="$CERT_DIR/screentra-cast-local-ca.key"
    local ca_cert="$CERT_DIR/screentra-cast-local-ca.crt"
    local server_key="$CERT_DIR/signage-server.key"
    local server_csr="$TMP/signage-server.csr"
    local server_cert="$CERT_DIR/signage-server.crt"
    local ext_file="$TMP/signage-server-openssl.cnf"

    mkdir -p "$CERT_DIR" "$TMP" "$BOARD_INSTALL_DIR/static/install"
    chmod 700 "$CERT_DIR"

    if [ ! -s "$ca_key" ] || [ ! -s "$ca_cert" ] || [ ! -s "$server_key" ] || [ ! -s "$server_cert" ]; then
        log "Generating persistent local TLS CA and server certificate..."
        umask 077
        openssl genrsa -out "$ca_key" 4096 >/dev/null 2>&1
        openssl req -x509 -new -sha256 -days 3650 -key "$ca_key" -out "$ca_cert" \
            -subj "/C=US/O=Screentra Cast/CN=Screentra Cast Local CA" \
            -addext "basicConstraints=critical,CA:TRUE,pathlen:1" \
            -addext "keyUsage=critical,keyCertSign,cRLSign" >/dev/null 2>&1
        openssl genrsa -out "$server_key" 2048 >/dev/null 2>&1

        {
            printf '%s\n' '[v3_server]' 'basicConstraints=critical,CA:FALSE' 'keyUsage=critical,digitalSignature,keyEncipherment' 'extendedKeyUsage=serverAuth' "subjectAltName=DNS:$LOCAL_HOSTNAME,DNS:signage-server,DNS:localhost,IP:127.0.0.1"
            if [[ "$TARGET_HOST" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
                printf 'subjectAltName=DNS:%s,DNS:%s,DNS:signage-server,DNS:localhost,IP:127.0.0.1,IP:%s\n' "$LOCAL_HOSTNAME" "$TARGET_HOST" "$TARGET_HOST"
            else
                printf 'subjectAltName=DNS:%s,DNS:%s,DNS:signage-server,DNS:localhost,IP:127.0.0.1\n' "$LOCAL_HOSTNAME" "$TARGET_HOST"
            fi
        } > "$ext_file"
        # Keep exactly one subjectAltName directive in the OpenSSL extension file.
        python3 - "$ext_file" <<'PY'
from pathlib import Path
import sys
p = Path(sys.argv[1])
lines = p.read_text().splitlines()
san = [line for line in lines if line.startswith('subjectAltName=')][-1]
p.write_text('\n'.join(line for line in lines if not line.startswith('subjectAltName=')) + '\n' + san + '\n')
PY
        openssl req -new -sha256 -key "$server_key" -out "$server_csr" \
            -subj "/C=US/O=Screentra Cast/CN=$LOCAL_HOSTNAME" >/dev/null 2>&1
        openssl x509 -req -sha256 -days 825 -in "$server_csr" -CA "$ca_cert" -CAkey "$ca_key" \
            -CAcreateserial -out "$server_cert" -extfile "$ext_file" -extensions v3_server >/dev/null 2>&1
        rm -f "$server_csr" "$ext_file" "$CERT_DIR/screentra-cast-local-ca.srl" "${ca_cert}.srl"
    else
        log "Preserving existing local TLS CA and server certificate."
    fi

    chown root:"$BOARD_USER" "$CERT_DIR"
    chmod 0750 "$CERT_DIR"
    chown root:root "$ca_key" "$ca_cert"
    chmod 600 "$ca_key"
    chmod 644 "$ca_cert"
    chown "$BOARD_USER:$BOARD_USER" "$server_key" "$server_cert"
    chmod 600 "$server_key"
    chmod 644 "$server_cert"

    # Publish only the public CA certificate. Never publish the CA private key.
    install -o "$BOARD_USER" -g "$BOARD_USER" -m 0644 "$ca_cert" "$BOARD_INSTALL_DIR/static/install/screentra-cast-signage-ca.crt"
    log "Local HTTPS ready for https://$LOCAL_HOSTNAME:3000"
}

# ── Pre-flight ───────────────────────────────────────────────────────────────
log "=== Screentra Cast Server Release Installer ==="
log "Release:          $RELEASE_BASE_URL"
log "Target user:      $BOARD_USER"
log "Install dir:      $BOARD_INSTALL_DIR"
log "Data dir:         $BOARD_DATA_DIR"

# ── Create board user if missing ──────────────────────────────────────────────
if ! id "$BOARD_USER" >/dev/null 2>&1; then
    log "Creating user '$BOARD_USER'..."
    useradd -r -m -d "$BOARD_HOME" -s /bin/bash "$BOARD_USER"
else
    log "User '$BOARD_USER' already exists."
fi

ensure_ffmpeg
ensure_share_tools

if [ ! -f "$ENV_FILE" ] || [ -f "$FRESH_MARKER" ]; then
    FRESH_INSTALL="true"
    mkdir -p "$BOARD_INSTALL_DIR"
    : > "$FRESH_MARKER"
    log "Fresh install detected (or a previous fresh install did not finish); PostgreSQL will be provisioned."
    provision_postgresql
fi
provision_update_pubkey


# ── Create directories ────────────────────────────────────────────────────────
log "Creating directories..."
mkdir -p "$BOARD_INSTALL_DIR/static" \
         "$BOARD_DATA_DIR/uploads" \
         "$BOARD_DATA_DIR/trash" \
         "$BOARD_DATA_DIR/backups" \
         "$LOG_DIR" \
         "$TMP" \
         "$BOARD_HOME/.config/systemd/user"
chown -R "$BOARD_USER:$BOARD_USER" "$BOARD_HOME"
log "Directories created."

# ── Download release assets ────────────────────────────────────────────────────
mkdir -p "$TMP"
rm -f "$TMP/screentra-cast-server-update.tar.gz" "$TMP/SHA256SUMS"
RELEASE_FORMAT="update-bundle"
if _dl "$UPDATE_BUNDLE_URL" "$TMP/screentra-cast-server-update.tar.gz" 2>/dev/null; then
    log "Installing from the signed server update bundle."
    install_from_update_bundle
else
    RELEASE_FORMAT="legacy"
    log "No signed update bundle in this release; using the legacy SHA256SUMS assets."
    log "Downloading release checksums..."
    mkdir -p "$TMP"
    CHECKSUMS_FILE="$TMP/SHA256SUMS"
    _dl "$CHECKSUMS_URL" "$CHECKSUMS_FILE"
    _dl "$SERVER_URL" "$TMP/$RELEASE_BINARY_NAME"
    verify_release_asset "$RELEASE_BINARY_NAME"
    mv "$TMP/$RELEASE_BINARY_NAME" "$BIN"
    chown "$BOARD_USER:$BOARD_USER" "$BIN"
    chmod +x "$BIN"
    log "Binary installed: $BIN"

    _dl "$STATIC_URL" "$TMP/screentra-cast-static.tar.gz"
    verify_release_asset "screentra-cast-static.tar.gz"

    # Extract regular files only after validating every archive member.
    log "Extracting static files..."
    STAGING_DIR="$TMP/static-staging"
    rm -rf "$STAGING_DIR"
    mkdir -p "$STAGING_DIR" "$BOARD_INSTALL_DIR/static"
    python3 - "$TMP/screentra-cast-static.tar.gz" "$STAGING_DIR" <<'PY'
import pathlib, sys, tarfile
archive, target = map(pathlib.Path, sys.argv[1:])
with tarfile.open(archive, 'r:gz') as tf:
    members = tf.getmembers()
    for m in members:
        p = pathlib.PurePosixPath(m.name)
        if p.is_absolute() or '..' in p.parts or not m.isfile():
            raise SystemExit(f'unsafe static archive member: {m.name}')
    for m in members:
        out = target.joinpath(*pathlib.PurePosixPath(m.name).parts)
        out.parent.mkdir(parents=True, exist_ok=True)
        with tf.extractfile(m) as src, out.open('wb') as dst:
            dst.write(src.read())
        out.chmod(m.mode & 0o777)
PY
    cp -a "$STAGING_DIR/." "$BOARD_INSTALL_DIR/static/"
    rm -rf "$STAGING_DIR"
    chown -R "$BOARD_USER:$BOARD_USER" "$BOARD_INSTALL_DIR/static/"
    [ -d "$BOARD_INSTALL_DIR/static/js" ] || { log "FATAL: static extraction did not produce js/."; exit 1; }
    log "Static files extracted OK."
fi

# Install the root-only share helper separately from the board service user.
SHARE_HELPER_SOURCE="$BOARD_INSTALL_DIR/static/install/screentra-share-helper.py"
if [ ! -f "$SHARE_HELPER_SOURCE" ]; then
    log "FATAL: static release is missing the dashboard SMB/NFS helper."
    exit 1
fi
install -o root -g root -m 0755 "$SHARE_HELPER_SOURCE" /usr/local/libexec/screentra-cast-share-helper
# The server unit runs with NoNewPrivileges=yes, so it cannot use sudo. It reaches the root helper
# through a socket that only root and the service group can open; systemd starts one helper per
# connection with the request on stdin and the JSON answer on stdout.
cat > /etc/systemd/system/screentra-cast-share-helper.socket <<SOCKET
[Unit]
Description=Screentra Cast backup share helper socket

[Socket]
ListenStream=/run/screentra-cast-share-helper.sock
SocketUser=root
SocketGroup=$BOARD_USER
SocketMode=0660
Accept=yes
MaxConnections=4

[Install]
WantedBy=sockets.target
SOCKET
cat > /etc/systemd/system/screentra-cast-share-helper@.service <<'HELPER'
[Unit]
Description=Screentra Cast backup share helper (SMB/NFS mount)

[Service]
ExecStart=/usr/local/libexec/screentra-cast-share-helper
StandardInput=socket
StandardOutput=socket
StandardError=journal
User=root
RuntimeMaxSec=150
HELPER
# The sudo rule used before 0.1.14 never worked under NoNewPrivileges; remove it.
rm -f /etc/sudoers.d/screentra-cast-share-helper
systemctl daemon-reload
systemctl enable --now screentra-cast-share-helper.socket
log "Dashboard SMB/NFS helper installed behind a root-owned socket."

if [ "$FRESH_INSTALL" = "true" ]; then
    provision_local_tls
fi

# Make the signed installer archive available to clients (update bundles already carry it in static/install).
mkdir -p "$BOARD_INSTALL_DIR/static/install"
if [ "$RELEASE_FORMAT" = "legacy" ]; then
    _dl "$INSTALLERS_URL" "$TMP/screentra-cast-installers.tar.gz"
    verify_release_asset "screentra-cast-installers.tar.gz"
    cp "$TMP/screentra-cast-installers.tar.gz" "$BOARD_INSTALL_DIR/static/install/"
    chown "$BOARD_USER:$BOARD_USER" "$BOARD_INSTALL_DIR/static/install/screentra-cast-installers.tar.gz"
    log "Client installers tarball saved to static/install/."
fi

# ── Write env file ────────────────────────────────────────────────────────────
log "Writing env file..."
declare -A env_lines

if [ -f "$ENV_FILE" ]; then
    while IFS='=' read -r k v; do
        # The file is written with printf %q (backslash-escaped); undo one level of escaping here, otherwise every
        # upgrade doubles the backslashes in values with spaces (the PostgreSQL URL) and the server cannot start.
        # (sed, not eval: this file belongs to the unprivileged service user.)
        v=$(printf '%s' "$v" | sed 's/\\\(.\)/\1/g')
        [ -n "$k" ] && env_lines["$k"]="$v"
    done < "$ENV_FILE"
fi

if [ "$FRESH_INSTALL" = "true" ]; then
    env_lines[SIGNAGE_REPOSITORY_BACKEND]="postgres"
    env_lines[SIGNAGE_DATABASE_URL]="host=/var/run/postgresql dbname=$POSTGRES_DB user=$BOARD_USER"
elif [ "${env_lines[SIGNAGE_REPOSITORY_BACKEND]:-}" != "postgres" ]; then
    log "FATAL: Existing installation is not PostgreSQL-backed (SIGNAGE_REPOSITORY_BACKEND is not 'postgres'). This server version has no SQLite support. Migrate the old SQLite database with tools/migrate_sqlite_to_postgres.py first, then rerun the installer."
    exit 1
elif [ -z "${env_lines[SIGNAGE_DATABASE_URL]:-}" ]; then
    log "FATAL: Existing PostgreSQL installation is missing SIGNAGE_DATABASE_URL."
    exit 1
fi

if [ -n "$ADMIN_PASSWORD" ]; then
    env_lines[SIGNAGE_ADMIN_PASSWORD]="$ADMIN_PASSWORD"
    unset 'env_lines[SIGNAGE_ADMIN_PASSWORD_HASH]'
elif [ -z "${env_lines[SIGNAGE_ADMIN_PASSWORD_HASH]:-}" ] && [ -z "${env_lines[SIGNAGE_ADMIN_PASSWORD]:-}" ]; then
    # Fresh installs use an unreachable bootstrap secret. The end user creates
    # the first real admin account through the web setup screen.
    env_lines[SIGNAGE_ADMIN_PASSWORD_HASH]="$(head -c 32 /dev/urandom | sha256sum | cut -d' ' -f1)"
fi

env_lines[SIGNAGE_LISTEN_ADDR]="$BOARD_LISTEN_ADDR"
env_lines[SIGNAGE_DATA_DIR]="$BOARD_DATA_DIR"
if [ "$FRESH_INSTALL" = "true" ]; then
    env_lines[SCREENTRA_CAST_SERVER_URL]="https://${TARGET_HOST}:3000"
    env_lines[SIGNAGE_TLS]="1"
    env_lines[SIGNAGE_SECONDARY_TLS]="1"
    env_lines[SIGNAGE_TLS_CERT]="$CERT_DIR/signage-server.crt"
    env_lines[SIGNAGE_TLS_KEY]="$CERT_DIR/signage-server.key"
fi
env_lines[SIGNAGE_STATIC_DIR]="$BOARD_INSTALL_DIR/static"

if [ -z "${env_lines[SIGNAGE_AUTH_SECRET]:-}" ]; then
    env_lines[SIGNAGE_AUTH_SECRET]="$(head -c 32 /dev/urandom | base64)"
fi

{
    printf '# Generated by screentra-cast-server-install.sh\n'
    for k in "${!env_lines[@]}"; do
        printf '%s=%q\n' "$k" "${env_lines[$k]}"
    done
} > "$ENV_FILE.tmp"
mv "$ENV_FILE.tmp" "$ENV_FILE"
chown "$BOARD_USER:$BOARD_USER" "$ENV_FILE"
chmod 600 "$ENV_FILE"
log "Env file written: $ENV_FILE"

if [ "$FRESH_INSTALL" = "true" ]; then
    POSTGRES_URL="host=/var/run/postgresql dbname=$POSTGRES_DB user=$BOARD_USER"
    log "Applying PostgreSQL schema..."
    runuser -u "$BOARD_USER" -- env SIGNAGE_DATABASE_URL="$POSTGRES_URL" "$BIN" --postgres-schema
    runuser -u "$BOARD_USER" -- env PGHOST=/var/run/postgresql PGDATABASE="$POSTGRES_DB" PGUSER="$BOARD_USER" psql -Atqc "SELECT 1" >/dev/null
    log "PostgreSQL schema and peer authentication verified."
    rm -f "$FRESH_MARKER"
fi

# ── Write systemd system service ──────────────────────────────────────────────
log "Writing systemd service..."
mkdir -p /etc/systemd/system
cat > /etc/systemd/system/screentra-cast-server.service << 'EOF'
[Unit]
Description=Screentra Cast Digital Signage Server
After=network.target

[Service]
Type=simple
User=board
EnvironmentFile=/home/board/server/server.env
ExecStart=/home/board/server/screentra-cast-server
WorkingDirectory=/home/board/server
Restart=on-failure
RestartSec=5s
# In-app updates restart the server by exiting with status 75 after the new binary is in place (the unit is hardened
# with NoNewPrivileges, so the server cannot run `sudo systemctl restart`).  Restart on that status whatever
# Restart= says, and do not report it as a failure.  Servers installed before 0.1.13-rc.3 (Restart=on-failure
# without these two lines) restart on it too, because it is a non-zero exit.
RestartForceExitStatus=75
SuccessExitStatus=75
StandardOutput=journal
StandardError=journal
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
CapabilityBoundingSet=

[Install]
WantedBy=multi-user.target
EOF
log "Service file written."

# ── Enable and start service ─────────────────────────────────────────────────
log "Starting service..."
systemctl daemon-reload
systemctl enable screentra-cast-server.service
# restart, not start: on an upgrade the old binary may still be running and would otherwise keep serving.
systemctl restart screentra-cast-server.service

# ── Wait for server ──────────────────────────────────────────────────────────
log "Waiting for server to start..."
port="${BOARD_LISTEN_ADDR#*:}"
startup_timeout="${SCREENTRA_CAST_STARTUP_TIMEOUT:-90}"
for i in $(seq 1 "$startup_timeout"); do
    # /api/setup/status is public; any HTTP answer (including 401 from an auth-protected route) means it is up.
    code="$(curl --silent --output /dev/null --write-out '%{http_code}' --cacert "$CERT_DIR/screentra-cast-local-ca.crt" \
        "https://127.0.0.1:$port/api/setup/status" 2>/dev/null || true)"
    if [ "$code" = "200" ] || [ "$code" = "401" ] || [ "$code" = "403" ]; then
        log "Server is up on HTTPS port $port."
        break
    fi
    if [ "$i" -eq "$startup_timeout" ]; then
        log "WARNING: Server did not respond within ${startup_timeout} seconds."
        log "Check: systemctl status $SERVICE_NAME"
        log "Check: journalctl -u $SERVICE_NAME"
    fi
    sleep 1
done

# ── Done ─────────────────────────────────────────────────────────────────────
if [ "$FRESH_INSTALL" = "true" ]; then
    DATABASE_SUMMARY="PostgreSQL database '$POSTGRES_DB' (local peer auth)"
else
    DATABASE_SUMMARY="PostgreSQL database configured in server.env"
fi
cat << EOF

Screentra Cast server installed.

  Binary:      $BIN
  Data dir:    $BOARD_DATA_DIR (uploads/trash/backups)
  Database:    $DATABASE_SUMMARY
  Config:      $ENV_FILE
  Bind:        $BOARD_LISTEN_ADDR
  Service:     $SERVICE_NAME (systemd, as $BOARD_USER)
  Log:         $LOG_FILE

Useful commands:
  sudo systemctl status $SERVICE_NAME
  sudo systemctl restart $SERVICE_NAME
  sudo journalctl -u $SERVICE_NAME -f

Open https://$LOCAL_HOSTNAME:${BOARD_LISTEN_ADDR#*:} in a browser after
mapping that hostname to this server on the local network.
Install the local CA from:
  https://$LOCAL_HOSTNAME:${BOARD_LISTEN_ADDR#*:}/install/screentra-cast-signage-ca.crt

No default admin password is created on a fresh install. If you supplied
ADMIN_PASSWORD, it remains available as a temporary bootstrap credential.

Cleanup (run as root after stopping the service):
  systemctl stop $SERVICE_NAME
  rm -rf $BOARD_HOME
  userdel $BOARD_USER

EOF
