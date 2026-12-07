"""Shared pytest setup.

The served player installer (static/install/player-client.sh and player-client/static/install/player-client.sh) is a
build output: tools/stamp-player-installer.py generates and stamps it from player-client/install/player-client.sh and
release-tag.txt. Generate it once per session so tests read the installer for the current sources.
"""
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def pytest_sessionstart(session):
    subprocess.run(
        [sys.executable, str(ROOT / "tools/stamp-player-installer.py")],
        cwd=ROOT,
        check=True,
        stdout=subprocess.DEVNULL,
    )
