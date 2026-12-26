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
    """0.1.13 offline-first: weather/traffic keep their last good answer while the server is down."""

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

    def test_warm_up_fills_the_cache_the_cached_page_reads(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp)
            layout = {'widgets': [
                {'widget_type': 'weather', 'props': {'lat': 40.4406, 'lon': -79.9959}},
                {'widget_type': 'traffic', 'props': {'lat': 40.4406, 'lon': -79.9959, 'radius_miles': 25}},
                {'widget_type': 'clock', 'props': {}},
            ]}
            (cache / 'assigned-layout-display-0.json').write_text(json.dumps(layout))
            reqs = renderer._live_data_warm_requests(cache)
            self.assertEqual(reqs, [
                ('/api/weather/forecast', 'lat=40.4406&lon=-79.9959'),
                ('/api/traffic/events', 'lat=40.4406&lon=-79.9959&radius_miles=25'),
            ])
            good = (200, 'application/json', json.dumps({'weather_meta': {}, 'events': []}).encode())
            with mock.patch.object(renderer, '_live_player_url', return_value='https://srv'), \
                    mock.patch.object(renderer, '_server_reachable', return_value=True), \
                    mock.patch.object(renderer, '_proxy_live_data_request', return_value=good):
                self.assertEqual(renderer._warm_live_data_cache_once(cache), 2)
            # The cached page formats the query its own way (JS numbers); it still hits the warmed entry.
            with mock.patch.object(renderer, '_proxy_live_data_request', side_effect=OSError('server down')):
                status, _, body = renderer._proxy_live_data_request_cached('/api/traffic/events', 'lat=40.4406&lon=-79.9959&radius_miles=25.0', cache)
            self.assertEqual(status, 200)
            self.assertTrue(json.loads(body)['offline_cache']['cached'])

    def test_expired_cache_is_ignored(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp)
            renderer._store_live_data(cache, '/api/traffic/events', 'q', 'application/json', b'{"events": []}')
            with mock.patch.object(renderer.time, 'time', return_value=renderer.time.time() + renderer.LIVE_DATA_CACHE_MAX_AGE_SECONDS + 10):
                self.assertIsNone(renderer._cached_live_data(cache, '/api/traffic/events', 'q'))

    def test_cacheable_offline_fallback_has_no_live_only_stale_marker(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp)
            good = (200, 'application/json', json.dumps({'events': [{'id': '1'}]}).encode())
            with mock.patch.object(renderer, '_proxy_live_data_request', return_value=good), \
                    mock.patch.object(renderer, '_refresh_player_cache_policy'):
                renderer._proxy_live_data_request_cached('/api/traffic/events', 'lat=1&lon=2', cache)
            with mock.patch.object(renderer, '_proxy_live_data_request', side_effect=OSError('server down')):
                status, _, body = renderer._proxy_live_data_request_cached('/api/traffic/events', 'lat=1&lon=2', cache)
            data = json.loads(body)
            self.assertEqual(status, 200)
            self.assertTrue(data['offline_cache']['cached'])
            self.assertNotIn('stale_marker', data)
            self.assertFalse(data['offline_cache'].get('stale_marker'))

    def test_live_only_does_not_silently_serve_stale_cache(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp)
            renderer._store_live_data(cache, '/api/traffic/events', 'lat=1&lon=2', 'application/json', b'{"events": [{"id": "old"}]}')
            renderer._write_player_cache_policy(cache, '/api/traffic/events', 'live-only')
            with mock.patch.object(renderer, '_proxy_live_data_request', side_effect=OSError('server down')):
                status, _, body = renderer._proxy_live_data_request_cached('/api/traffic/events', 'lat=1&lon=2', cache)
            data = json.loads(body)
            self.assertEqual(status, 200)
            self.assertTrue(data['offline_cache']['stale_marker'])
            self.assertIn('Live data unavailable', data['stale_marker'])


class SyncedFontTests(unittest.TestCase):
    def test_only_valid_synced_fonts_become_font_faces(self):
        with tempfile.TemporaryDirectory() as tmp:
            fonts = Path(tmp) / 'fonts'
            fonts.mkdir()
            (fonts / 'manifest.json').write_text(json.dumps({'fonts': [
                {'family': 'Lobster', 'weight': 400, 'filename': 'lobster-400.woff2', 'sha256': 'a' * 64},
                {'family': "Evil'}body{", 'weight': 400, 'filename': 'evil-400.woff2'},
                {'family': 'Bad', 'weight': 400, 'filename': '../etc/passwd'},
            ]}))
            css = renderer._synced_font_css(Path(tmp))
            self.assertIn("font-family:'Lobster'", css)
            self.assertIn('/assets/synced-fonts/lobster-400.woff2', css)
            self.assertNotIn('Evil', css)
            self.assertNotIn('passwd', css)

    def test_weather_icons_fall_back_to_the_saved_copy(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = '/assets/weather/meteocons/fill/clear-day.svg'
            with mock.patch.object(renderer, '_proxy_weather_icon_asset', return_value=(200, 'image/svg+xml', b'<svg/>')):
                renderer._proxy_weather_icon_asset_cached(path, Path(tmp))
            with mock.patch.object(renderer, '_proxy_weather_icon_asset', side_effect=OSError('down')):
                self.assertEqual(renderer._proxy_weather_icon_asset_cached(path, Path(tmp)), (200, 'image/svg+xml', b'<svg/>'))


if __name__ == '__main__':
    unittest.main()
