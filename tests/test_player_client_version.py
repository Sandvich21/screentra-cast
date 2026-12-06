import importlib.util
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BUILDER_PATH = ROOT / 'player-client/scripts/build-installer.py'
spec = importlib.util.spec_from_file_location('player_client_installer_builder', BUILDER_PATH)
assert spec is not None
builder = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(builder)


class PlayerClientVersionTests(unittest.TestCase):
    def test_rendered_installer_uses_cargo_release_version(self):
        cargo = (ROOT / 'Cargo.toml').read_text(encoding='utf-8')
        package = re.search(r'(?ms)^\[package\]\s.*?^version\s*=\s*"([^"]+)"', cargo)
        self.assertIsNotNone(package)
        version = package.group(1)
        rendered = builder.render_installer()
        self.assertIn(f'VERSION="${{RIPLEY_CLIENT_VERSION:-{version}}}"', rendered)
        self.assertIn(f"ap.add_argument('--version', default=os.environ.get('RIPLEY_CLIENT_VERSION', '{version}'))", rendered)
        self.assertNotIn(builder.RELEASE_VERSION_TOKEN, rendered)


if __name__ == '__main__':
    unittest.main()