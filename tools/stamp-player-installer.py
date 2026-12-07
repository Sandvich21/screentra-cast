#!/usr/bin/env python3
"""Generate, stamp, and optionally sign the served player installer at build time.

The installer that players download (static/install/player-client.sh) is generated from
player-client/install/player-client.sh and stamped with the release in release-tag.txt. It is a build
output: it is not committed, so it can never be stale. Release and nightly workflows run this script to
produce it and its detached signature right before they package the server update bundle.

  tools/stamp-player-installer.py                       generate and stamp only (unsigned; tests, local dev)
  tools/stamp-player-installer.py --sign-key KEY        also sign it with the client-update key
      [--pinned-pub PUB]                                and require that KEY matches the pinned public key
      [--bundle]                                        and build static/install/player-client-bundle.tar.gz
  tools/stamp-player-installer.py --ephemeral-key --bundle
                                                        dry run with a throwaway key (CI); nothing is published

Outputs (all git-ignored):
  player-client/static/install/player-client.sh(.sig)
  static/install/player-client.sh(.sig)
  static/install/player-client-bundle.tar.gz(.json)     with --bundle
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BUILDER = ROOT / "player-client/scripts/build-installer.py"
GENERATED = ROOT / "player-client/static/install/player-client.sh"
SERVED = ROOT / "static/install/player-client.sh"
SERVED_SIG = SERVED.with_name("player-client.sh.sig")
GENERATED_SIG = GENERATED.with_name("player-client.sh.sig")
BUNDLE = ROOT / "static/install/player-client-bundle.tar.gz"
DEFAULT_PINNED_PUB = ROOT / "static/install/screentra-cast-client-update.pub"


def run(*args: str, env: dict[str, str] | None = None) -> None:
    subprocess.run(list(args), check=True, cwd=ROOT, env=env)


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def verify(public_key: Path, signature: Path, data: Path) -> None:
    run("openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", str(public_key),
        "-sigfile", str(signature), "-in", str(data))


def stamp() -> str:
    run(sys.executable, str(BUILDER))
    SERVED.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(GENERATED, SERVED)
    SERVED.chmod(0o755)
    GENERATED.chmod(0o755)
    tag = (ROOT / "release-tag.txt").read_text(encoding="utf-8").strip()
    return tag


def sign(key: Path, pinned_pub: Path | None, work: Path) -> Path:
    derived = work / "client-update.pub"
    run("openssl", "pkey", "-in", str(key), "-pubout", "-out", str(derived))
    run("openssl", "pkeyutl", "-sign", "-rawin", "-inkey", str(key), "-in", str(SERVED), "-out", str(SERVED_SIG))
    verify(derived, SERVED_SIG, SERVED)
    if pinned_pub is not None:
        # The release key must be the one players pin, or every player would refuse the update.
        verify(pinned_pub, SERVED_SIG, SERVED)
    shutil.copyfile(SERVED_SIG, GENERATED_SIG)
    return derived


def bundle(key: Path, derived_pub: Path, pinned: bool) -> None:
    env = dict(os.environ, SCREENTRA_CAST_CLIENT_UPDATE_SIGNING_KEY=str(key))
    if not pinned:
        env["SCREENTRA_CAST_ALLOW_UNPINNED_CLIENT_KEY"] = "1"
    run(sys.executable, "tools/build-player-client-bundle.py", "--repo", ".", "--install-dir", ".",
        "--out", str(BUNDLE), env=env)
    # The bundle must carry exactly the installer and signature just produced, and the key that verifies them.
    with tempfile.TemporaryDirectory(prefix="stamp-bundle-check-") as temp:
        with tarfile.open(BUNDLE, "r:gz") as archive:
            archive.extractall(temp, filter="data")
        payload = next(Path(temp).iterdir()) / "payload/install"
        if (payload / "player-client.sh").read_bytes() != SERVED.read_bytes():
            raise SystemExit("bundle installer differs from the stamped installer")
        if (payload / "screentra-cast-client-update.pub").read_bytes() != derived_pub.read_bytes():
            raise SystemExit("bundle public key differs from the signing key")
        verify(payload / "screentra-cast-client-update.pub", payload / "player-client.sh.sig", payload / "player-client.sh")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    keys = parser.add_mutually_exclusive_group()
    keys.add_argument("--sign-key", type=Path, help="client-update Ed25519 private key (PEM)")
    keys.add_argument("--ephemeral-key", action="store_true", help="sign with a throwaway key (dry run)")
    parser.add_argument("--pinned-pub", type=Path, help=f"require the key to match this public key (release: {DEFAULT_PINNED_PUB.relative_to(ROOT)})")
    parser.add_argument("--bundle", action="store_true", help="also build static/install/player-client-bundle.tar.gz")
    args = parser.parse_args()
    if args.bundle and not (args.sign_key or args.ephemeral_key):
        parser.error("--bundle needs --sign-key or --ephemeral-key")
    if args.pinned_pub and args.ephemeral_key:
        parser.error("--pinned-pub cannot be used with --ephemeral-key")

    tag = stamp()
    result: dict[str, object] = {"release_tag": tag, "installer": str(SERVED.relative_to(ROOT)), "installer_sha256": sha256(SERVED), "signed": False}
    with tempfile.TemporaryDirectory(prefix="stamp-player-installer-") as temp:
        work = Path(temp)
        os.chmod(work, 0o700)
        key = args.sign_key
        if args.ephemeral_key:
            key = work / "ephemeral-client-update.key"
            run("openssl", "genpkey", "-algorithm", "ed25519", "-out", str(key))
        if key is not None:
            derived = sign(key, args.pinned_pub, work)
            result.update(signed=True, ephemeral=bool(args.ephemeral_key), signature_sha256=sha256(SERVED_SIG),
                          pinned_key_checked=args.pinned_pub is not None)
            if args.bundle:
                bundle(key, derived, pinned=not args.ephemeral_key)
                result.update(bundle=str(BUNDLE.relative_to(ROOT)), bundle_sha256=sha256(BUNDLE))
    print(json.dumps(result, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
