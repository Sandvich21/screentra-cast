import importlib.util
import json
import tempfile
import unittest
from pathlib import Path
from unittest import mock

MODULE_PATH = Path(__file__).resolve().parents[1] / 'player-client' / 'scripts' / 'screentra-player-renderer.py'
spec = importlib.util.spec_from_file_location('screentra_player_renderer_offline', MODULE_PATH)
renderer = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(renderer)


class OfflineLiveDataCacheTests(unittest.TestCase):
    """0.1.12-rc.2 offline-first: weather/traffic keep their last good answer while the server is down."""

    def test_last_good_answer_is_served_when_the_server_is_unreachable(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp)
            good = (200, 'application/json', json.dumps({'daily': {'time': []}, 'weather_meta': {}}).encode())
            with mock.patch.object(renderer, '_proxy_live_data_request', return_value=good):
                self.assertEqual(renderer._proxy_live_data_request_cached('/api/weather/forecast', 'lat=1&lon=2', cache), good)
            with mock.patch.object(renderer, '_proxy_live_data_request', side_effect=OSError('server down')):
                status, _, body = renderer._proxy_live_data_request_cached('/api/weather/forecast', 'lat=1&lon=2', cache)
            self.assertEqual(status, 200)
            data = json.loads(body)
            self.assertTrue(data['weather_meta']['stale'])
            self.assertIn('last_updated', data['weather_meta'])
            self.assertTrue(data['offline_cache']['cached'])

    def test_no_cache_and_bad_requests_are_not_masked(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp)
            with mock.patch.object(renderer, '_proxy_live_data_request', return_value=None):
                self.assertIsNone(renderer._proxy_live_data_request_cached('/api/traffic/events', 'lat=1', cache))
            bad = (400, 'application/json', b'{}')
            with mock.patch.object(renderer, '_proxy_live_data_request', return_value=bad):
                self.assertEqual(renderer._proxy_live_data_request_cached('/api/traffic/events', 'lat=1', cache), bad)

    def test_expired_cache_is_ignored(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp)
            renderer._store_live_data(cache, '/api/traffic/events', 'q', 'application/json', b'{"events": []}')
            with mock.patch.object(renderer.time, 'time', return_value=renderer.time.time() + renderer.LIVE_DATA_CACHE_MAX_AGE_SECONDS + 10):
                self.assertIsNone(renderer._cached_live_data(cache, '/api/traffic/events', 'q'))


if __name__ == '__main__':
    unittest.main()
