#!/bin/sh
# Rebuild the weather provider WASM, refresh its checksum and (optionally) pack the signed bundle.
#
#   ./build.sh                      # wasm + wasm.sha256 only
#   ./build.sh --pack KEY OUT_DIR   # also: screentra-addon pack package -o OUT_DIR/screentra.weather-<ver>.scpkg --key KEY
#
# Needs a Rust toolchain with the wasm32-unknown-unknown target (never installed on servers).  The build is
# deterministic for a given toolchain + Cargo.lock; CI compares the result with the committed wasm.sha256.
# SCREENTRA_ADDON_CLI may point at the `screentra-addon` binary (default: on PATH).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
target=${CARGO_TARGET_DIR:-$here/provider/target}
( cd "$here/provider" && CARGO_TARGET_DIR="$target" cargo build --locked --release --target wasm32-unknown-unknown )
cp "$target/wasm32-unknown-unknown/release/screentra_weather_provider.wasm" "$here/package/wasm/weather.wasm"
( cd "$here" && sha256sum package/wasm/weather.wasm > wasm.sha256 && cat wasm.sha256 )
if [ "${1:-}" = "--pack" ]; then
    key=$2; out=$3
    version=$(sed -n 's/^  "version": "\(.*\)",$/\1/p' "$here/package/manifest.json")
    mkdir -p "$out"
    "${SCREENTRA_ADDON_CLI:-screentra-addon}" pack "$here/package" -o "$out/screentra.weather-$version.scpkg" --key "$key"
fi
