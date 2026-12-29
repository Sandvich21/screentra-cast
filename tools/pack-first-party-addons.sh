#!/usr/bin/env bash
# Pack, sign and verify the bundled first-party add-ons (weather, traffic, camera, e-sign bridge, hall pass) for a release.
#
#   tools/pack-first-party-addons.sh pack   CLI KEY OUT_DIR   # pack + sign + verify into OUT_DIR
#   tools/pack-first-party-addons.sh verify CLI DIR           # verify the .scpkg files already in DIR
#
# CLI is the `screentra-addon` binary built from this tree; KEY is the first-party add-on signing key (PEM,
# PKCS#8).  Verification uses only the public key compiled into the server
# (addon-packages/first-party-trust.json), so a package that the server would not trust fails the build.
# Nothing secret is printed.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
TRUST_JSON="$ROOT/addon-packages/first-party-trust.json"
PACKAGES=(screentra-weather screentra-traffic screentra-camera screentra-esign-bridge screentra-hall-pass)
SERVER_VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$ROOT/Cargo.toml" | head -n1)

# max_server_version is exclusive. Fail early if a seed would not verify against this server
# (this is what blocked the v0.1.14 release assets). Cheap: no signing key required.
python3 - "$SERVER_VERSION" "$ROOT" <<'PY'
import json, sys
from pathlib import Path

def parse(v: str):
    core, _, pre = v.partition("-")
    parts = tuple(int(p) for p in core.split("."))
    return (parts, pre)

server = sys.argv[1]
root = Path(sys.argv[2])
server_v = parse(server)
for name in ("screentra-weather", "screentra-traffic", "screentra-camera", "screentra-esign-bridge", "screentra-hall-pass"):
    path = root / "addon-packages" / name / "package" / "manifest.json"
    manifest = json.loads(path.read_text())
    max_v = (manifest.get("compat") or {}).get("max_server_version")
    if not max_v or parse(max_v) <= server_v:
        print(
            f"{name}: max_server_version {max_v!r} is exclusive and does not accept server {server}",
            file=sys.stderr,
        )
        sys.exit(1)
print(f"first-party seed packages accept server {server} (max_server_version is exclusive)")
PY

mode=${1:?usage: pack|verify}
cli=${2:?screentra-addon binary}
[ -x "$cli" ] || { echo "not executable: $cli" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
chmod 700 "$work"
mkdir -m 700 "$work/trust"
install -m 600 "$TRUST_JSON" "$work/trust/trust.json"

verify_dir() {
    local dir=$1 n=0 f
    for f in "$dir"/*.scpkg; do
        [ -f "$f" ] || continue
        out=$("$cli" verify "$f" --trust-dir "$work/trust" --server-version "$SERVER_VERSION" --tier first_party) || {
            echo "VERIFY FAILED: $(basename "$f")" >&2
            exit 1
        }
        printf '%s\n' "$out" | grep -q '^VERIFIED ' || { echo "VERIFY FAILED: $(basename "$f")" >&2; exit 1; }
        printf '%s\n' "$out" | grep -E '^(VERIFIED|  tier|  key)' || true
        n=$((n + 1))
    done
    if [ "$n" -ne "${#PACKAGES[@]}" ]; then
        echo "expected ${#PACKAGES[@]} first-party packages in $dir, found $n" >&2
        exit 1
    fi
    echo "verified $n first-party packages against the built-in key (server $SERVER_VERSION)"
}

case "$mode" in
pack)
    key=${3:?signing key}
    out=${4:?output dir}
    # The secret must be the key the server trusts (compare raw Ed25519 public keys).
    expected=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["keys"][0]["public_key"])' "$TRUST_JSON")
    actual=$(openssl pkey -in "$key" -pubout -outform DER | tail -c 32 | base64 -w0)
    if [ "$expected" != "$actual" ]; then
        echo "the add-on signing key does not match the built-in first-party key" >&2
        exit 1
    fi
    mkdir -p "$out"
    rm -f "$out"/*.scpkg
    for pkg in "${PACKAGES[@]}"; do
        src="$ROOT/addon-packages/$pkg"
        if [ -f "$src/wasm.sha256" ] && ! (cd "$src" && sha256sum --quiet -c wasm.sha256 > /dev/null 2>&1); then
            echo "$pkg: package wasm does not match wasm.sha256" >&2
            exit 1
        fi
        read -r id version < <(python3 -c 'import json,sys; m=json.load(open(sys.argv[1])); print(m["id"], m["version"])' "$src/package/manifest.json")
        "$cli" pack "$src/package" -o "$out/$id-$version.scpkg" --key "$key" > /dev/null
    done
    verify_dir "$out"
    ;;
verify)
    verify_dir "${3:?dir}"
    ;;
*)
    echo "usage: $0 pack CLI KEY OUT_DIR | verify CLI DIR" >&2
    exit 2
    ;;
esac
