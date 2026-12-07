"""The stamped/signed player installer and player bundle are build outputs, never committed (0.1.18)."""
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
GENERATED = [
    "player-client/static/install/player-client.sh",
    "player-client/static/install/player-client.sh.sig",
    "static/install/player-client.sh",
    "static/install/player-client.sh.sig",
    "static/install/player-client-bundle.tar.gz",
    "static/install/player-client-bundle.tar.gz.json",
]


def git(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True)


class StampedInstallerIsABuildOutput(unittest.TestCase):
    def setUp(self):
        if git("rev-parse", "--is-inside-work-tree").returncode != 0:
            self.skipTest("not a git checkout")

    def test_generated_installer_files_are_not_tracked(self):
        tracked = git("ls-files", "--", *GENERATED).stdout.split()
        self.assertEqual(tracked, [], "stamped installer outputs must not be committed")

    def test_generated_installer_files_are_ignored(self):
        for path in GENERATED:
            self.assertEqual(git("check-ignore", "-q", "--no-index", path).returncode, 0, path)

    def test_pinned_client_update_key_stays_committed(self):
        tracked = git("ls-files", "--", "static/install/screentra-cast-client-update.pub",
                      "player-client/static/install/screentra-cast-client-update.pub").stdout.split()
        self.assertEqual(len(tracked), 2)

    def test_release_and_nightly_stamp_and_sign_before_packaging(self):
        for name in ("release-server-update.yml", "nightly.yml"):
            workflow = (ROOT / ".github/workflows" / name).read_text(encoding="utf-8")
            stamp = workflow.index("tools/stamp-player-installer.py")
            self.assertIn("--pinned-pub static/install/screentra-cast-client-update.pub", workflow)
            self.assertLess(stamp, workflow.index("--build-update-bundle"), name)
            self.assertNotIn("cp player-client/static/install/player-client.sh static/install/player-client.sh", workflow)

    def test_ci_runs_the_release_packaging_dry_run(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        self.assertIn("tools/stamp-player-installer.py --ephemeral-key --bundle", workflow)
        self.assertIn("Release packaging dry run", workflow)


if __name__ == "__main__":
    unittest.main()
