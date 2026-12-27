import importlib.util
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('release_tag_builder', ROOT / 'player-client/scripts/build-installer.py')
builder = importlib.util.module_from_spec(spec)
spec.loader.exec_module(builder)


def cargo_version() -> str:
    cargo = (ROOT / 'Cargo.toml').read_text(encoding='utf-8')
    return re.search(r'(?ms)^\[package\]\s.*?^version\s*=\s*"([^"]+)"', cargo).group(1)


class ReleaseTagTests(unittest.TestCase):
    def tag(self) -> str:
        return (ROOT / 'release-tag.txt').read_text(encoding='utf-8').strip()

    def test_tag_file_is_a_version_tag_for_the_cargo_version(self):
        tag = self.tag()
        self.assertRegex(tag, r'^v\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$')
        self.assertEqual(tag[1:].split('-')[0], cargo_version(), 'an RC bump changes release-tag.txt only, never the base version')

    def test_player_client_is_stamped_with_the_exact_release(self):
        version = self.tag()[1:]
        self.assertEqual(builder.release_version(), version)
        rendered = builder.render_installer()
        self.assertIn(f'VERSION="${{RIPLEY_CLIENT_VERSION:-{version}}}"', rendered)
        self.assertNotIn(builder.RELEASE_VERSION_TOKEN, rendered)

    def test_release_workflow_refuses_a_stale_tag_file(self):
        workflow = (ROOT / '.github/workflows/release-server-update.yml').read_text(encoding='utf-8')
        self.assertIn('release-tag.txt', workflow)
        self.assertIn('github.event.release.tag_name', workflow)
        self.assertLess(workflow.index('release-tag.txt'), workflow.index('cargo build --release'))

    def test_client_updater_reports_its_release_to_the_server(self):
        updater = (ROOT / 'player-client/scripts/screentra-cast-client-updater.py').read_text(encoding='utf-8')
        installer = (ROOT / 'player-client/install/player-client.sh').read_text(encoding='utf-8')
        self.assertIn("&current_version=", updater)
        self.assertIn("install_dir / 'VERSION'", updater)
        self.assertRegex(updater, r'(?m)^import re$')
        self.assertIn("<<'PY_UPDATER'", installer)


if __name__ == '__main__':
    unittest.main()
