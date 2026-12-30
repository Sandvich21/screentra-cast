#!/usr/bin/env bash
# Idempotent Cloud Agent install. Mirrors .github/workflows/ci.yml:
# Rust stable + clippy, PostgreSQL, Node 22, Python 3.12 + pytest, Chrome,
# OpenSSL, and ffmpeg (camera UDP relay). No secrets.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

NODE_VERSION="22.24.0"
NODE_SHA256="d97f6cf3dcda8aac8401ffc168b0e6b6debb387a10816752e40e4bc88de33fa2"
NODE_PREFIX="/usr/local/lib/nodejs/node-v${NODE_VERSION}-linux-x64"

need_cmd() {
  command -v "$1" >/dev/null 2>&1
}

apt_install() {
  sudo DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$@"
}

ensure_packages() {
  sudo apt-get update
  apt_install \
    build-essential \
    ca-certificates \
    cmake \
    curl \
    ffmpeg \
    openssl \
    pkg-config \
    postgresql \
    postgresql-contrib \
    python3 \
    python3-pip \
    xz-utils
}

ensure_rust() {
  if ! need_cmd rustup; then
    echo "install: rustup is required to install the CI Rust stable toolchain" >&2
    exit 1
  fi
  rustup toolchain install stable --component clippy --profile minimal
  rustup default stable
}

ensure_node() {
  if [ ! -x "${NODE_PREFIX}/bin/node" ]; then
    tmp="$(mktemp -d)"
    curl -fsSL -o "${tmp}/node.tar.xz" \
      "https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-x64.tar.xz"
    echo "${NODE_SHA256}  ${tmp}/node.tar.xz" | sha256sum -c -
    sudo mkdir -p /usr/local/lib/nodejs
    sudo tar -xJf "${tmp}/node.tar.xz" -C /usr/local/lib/nodejs --no-same-owner
    rm -rf "$tmp"
  fi

  sudo ln -sfn "${NODE_PREFIX}/bin/node" /usr/local/bin/node
  sudo ln -sfn "${NODE_PREFIX}/bin/npm" /usr/local/bin/npm
  sudo ln -sfn "${NODE_PREFIX}/bin/npx" /usr/local/bin/npx

  # Cloud Agent PATH can put another Node ahead of /usr/local/bin.
  if need_cmd node && ! node --version | grep -q "^v${NODE_VERSION}$"; then
    node_dir="$(dirname "$(command -v node)")"
    if [ -w "$node_dir" ]; then
      ln -sfn "${NODE_PREFIX}/bin/node" "${node_dir}/node"
    elif sudo -n true 2>/dev/null; then
      sudo ln -sfn "${NODE_PREFIX}/bin/node" "${node_dir}/node"
    fi
  fi
}

ensure_chrome() {
  if need_cmd google-chrome; then
    return 0
  fi
  tmp="$(mktemp -d)"
  curl -fsSL -o "${tmp}/chrome.deb" \
    https://dl.google.com/linux/direct/google-chrome-stable_current_amd64.deb
  sudo apt-get update
  sudo DEBIAN_FRONTEND=noninteractive apt-get install -y "${tmp}/chrome.deb"
  rm -rf "$tmp"
}

ensure_python_deps() {
  python3 -m pip install pytest
}

warm_rust() {
  cargo fetch --locked
  cargo fetch --locked --manifest-path addon-host/Cargo.toml
  cargo build --tests --locked
  cargo build --tests --locked --manifest-path addon-host/Cargo.toml
}

stamp_installer() {
  python3 tools/stamp-player-installer.py
}

ensure_packages
ensure_rust
ensure_node
ensure_chrome
ensure_python_deps
warm_rust
stamp_installer

echo "install: rustc $(rustc --version)"
echo "install: node $(node --version) ($(command -v node))"
echo "install: python $(python3 --version)"
echo "install: postgres $(ls -d /usr/lib/postgresql/*/bin 2>/dev/null | sort -V | tail -1)"
