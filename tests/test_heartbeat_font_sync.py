import hashlib
import importlib.util
import io
import json
import tempfile
import unittest
from pathlib import Path
from unittest import mock

MODULE_PATH = Path(__file__).resolve().parents[1] / 'player-client' / 'scripts' / 'screentra-player-heartbeat.py'
SPEC = importlib.util.spec_from_file_location('screentra_player_heartbeat_fonts', MODULE_PATH)
heartbeat = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(heartbeat)


class _Resp(io.BytesIO):
    def __enter__(self):
        return self

    def __exit__(self, *a):
        return False


class FontSyncTests(unittest.TestCase):
    """0.1.12-rc.2: installed server fonts are mirrored into the client cache, verified by SHA-256."""

    def run_sync(self, cache, files, listing):
        def fake_open(req, timeout=10):
            url = req.full_url
            if url.endswith('/api/fonts/installed'):
                return _Resp(json.dumps(listing).encode())
            name = url.rsplit('/', 1)[1]
            if name in files:
                return _Resp(files[name])
            raise OSError('server down')
        with mock.patch.object(heartbeat, 'urlopen_ripley', side_effect=fake_open), \
                mock.patch.object(heartbeat, 'client_auth_headers', return_value={}):
            return heartbeat.sync_installed_fonts('https://server.example:3000', cache)

    def test_sync_verifies_writes_manifest_and_prunes(self):
        with tempfile.TemporaryDirectory() as tmp:
            good = b'wOF2-lobster'
            listing = [
                {'family': 'Lobster', 'weight': 400, 'filename': 'lobster-400.woff2', 'sha256': hashlib.sha256(good).hexdigest()},
                {'family': 'Tampered', 'weight': 400, 'filename': 'tampered-400.woff2', 'sha256': '0' * 64},
                {'family': 'Bad', 'weight': 400, 'filename': '../x.woff2', 'sha256': '0' * 64},
            ]
            status = self.run_sync(tmp, {'lobster-400.woff2': good, 'tampered-400.woff2': b'other'}, listing)
            self.assertEqual(status['fonts'], 1)
            self.assertEqual((Path(tmp) / 'fonts' / 'lobster-400.woff2').read_bytes(), good)
            self.assertFalse((Path(tmp) / 'fonts' / 'tampered-400.woff2').exists())
            manifest = json.loads((Path(tmp) / 'fonts' / 'manifest.json').read_text())
            self.assertEqual([f['family'] for f in manifest['fonts']], ['Lobster'])
            # Removed on the server -> removed from the cache.
            self.run_sync(tmp, {}, [])
            self.assertFalse((Path(tmp) / 'fonts' / 'lobster-400.woff2').exists())

    def test_listing_failure_keeps_the_cache(self):
        with tempfile.TemporaryDirectory() as tmp:
            good = b'wOF2-a'
            listing = [{'family': 'A', 'weight': 400, 'filename': 'a-400.woff2', 'sha256': hashlib.sha256(good).hexdigest()}]
            self.run_sync(tmp, {'a-400.woff2': good}, listing)
            with mock.patch.object(heartbeat, 'urlopen_ripley', side_effect=OSError('down')):
                with self.assertRaises(OSError):
                    heartbeat.sync_installed_fonts('https://server.example:3000', tmp)
            self.assertTrue((Path(tmp) / 'fonts' / 'a-400.woff2').exists())


if __name__ == '__main__':
    unittest.main()
