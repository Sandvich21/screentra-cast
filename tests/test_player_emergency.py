#!/usr/bin/env python3
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
EMERGENCY_PATH = ROOT / 'player-client' / 'scripts' / 'screentra-player-emergency.py'
RENDERER_PATH = ROOT / 'player-client' / 'scripts' / 'screentra-player-renderer.py'
HEARTBEAT_PATH = ROOT / 'player-client' / 'scripts' / 'screentra-player-heartbeat.py'

spec = importlib.util.spec_from_file_location('screentra_player_emergency', EMERGENCY_PATH)
emergency = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(emergency)

renderer_spec = importlib.util.spec_from_file_location('screentra_player_renderer_emergency', RENDERER_PATH)
renderer = importlib.util.module_from_spec(renderer_spec)
assert renderer_spec.loader is not None
renderer_spec.loader.exec_module(renderer)

heartbeat_spec = importlib.util.spec_from_file_location('screentra_player_heartbeat_emergency', HEARTBEAT_PATH)
heartbeat = importlib.util.module_from_spec(heartbeat_spec)
assert heartbeat_spec.loader is not None
heartbeat_spec.loader.exec_module(heartbeat)


ALERT = {
    'id': 'emg-1',
    'version': 1,
    'title': 'LOCKDOWN',
    'message': 'Stay put',
    'severity': 'critical',
    'template': 'lockdown',
    'colors': {'background': '#7f1d1d', 'foreground': '#ffffff', 'accent': '#fecaca'},
}


class EmergencyOverlayStateTests(unittest.TestCase):
    def test_active_config_paints_builtin_overlay_and_blocks_kiosk(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp)
            emergency.apply_config(cache, {'emergency': ALERT})
            model = emergency.overlay_model(cache)
            self.assertTrue(model['active'])
            self.assertTrue(model['use_builtin'])
            self.assertTrue(model['block_kiosk_input'])
            html = emergency.overlay_html(model)
            self.assertIn('LOCKDOWN', html)
            self.assertIn('screentra-emergency-overlay', html)
            self.assertIn('z-index:2147483647', html)

    def test_cleared_config_removes_overlay(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp)
            emergency.apply_config(cache, {'emergency': ALERT})
            emergency.apply_config(cache, {'emergency': None})
            model = emergency.overlay_model(cache)
            self.assertFalse(model['active'])
            self.assertIsNone(model['alert'])

    def test_restart_keeps_last_active_alert_until_config_clears_it(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp)
            emergency.apply_config(cache, {'emergency': ALERT})
            restarted = emergency.overlay_model(cache)
            self.assertTrue(restarted['active'])
            self.assertEqual(restarted['alert']['id'], 'emg-1')
            kept = emergency.apply_config(cache, None)
            self.assertTrue(kept['active'])
            emergency.apply_config(cache, {'emergency': None})
            self.assertFalse(emergency.overlay_model(cache)['active'])

    def test_cached_layout_is_used_when_present(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp)
            layout = {'id': 'layout-emg', 'widgets': []}
            (cache / 'assigned-layout.json').write_text(json.dumps(layout))
            alert = dict(ALERT, layout_id='layout-emg')
            emergency.apply_config(cache, {'emergency': alert})
            model = emergency.overlay_model(cache)
            self.assertFalse(model['use_builtin'])
            self.assertEqual(model['layout']['id'], 'layout-emg')

    def test_ack_payload_and_duplicate_suppression(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp)
            payload = emergency.ack_payload(ALERT, 0, 'displayed')
            self.assertEqual(payload['alert_id'], 'emg-1')
            self.assertEqual(payload['state'], 'displayed')
            emergency.mark_acked(cache, 'emg-1', 1, 0, 'displayed')
            self.assertTrue(emergency.already_acked(cache, 'emg-1', 1, 0, 'displayed'))
            self.assertTrue(emergency.already_acked(cache, 'emg-1', 1, 0, 'received'))

    def test_renderer_posts_ack_with_client_token(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp)
            emergency.apply_config(cache, {'emergency': ALERT})
            posted = []

            class FakeResponse:
                status = 200
                def __enter__(self):
                    return self
                def __exit__(self, *args):
                    return False

            def fake_urlopen(req, timeout=8, context=None):
                posted.append({
                    'url': req.full_url,
                    'headers': dict(req.headers),
                    'body': json.loads(req.data.decode()),
                })
                return FakeResponse()

            with mock.patch.object(renderer, '_emergency', emergency), \
                    mock.patch.object(renderer, '_live_player_url', return_value='https://signage.example'), \
                    mock.patch.object(renderer, '_client_id_from_env', return_value='player-1'), \
                    mock.patch.object(renderer, '_client_auth_token', return_value='t' * 32), \
                    mock.patch.object(renderer.urllib.request, 'urlopen', side_effect=fake_urlopen):
                result = renderer._post_emergency_ack(cache, {'state': 'displayed', 'alert_id': 'emg-1', 'version': 1})
            self.assertTrue(result['ok'])
            self.assertGreaterEqual(len(posted), 1)
            self.assertIn('/api/clients/player-1/emergency-ack', posted[-1]['url'])
            self.assertEqual([item['body']['state'] for item in posted], ['received', 'displayed'])
            self.assertTrue(any(key.lower() == 'x-screentra-client-token' for key in posted[-1]['headers']))

    def test_heartbeat_advertises_emergency_capability(self):
        source = HEARTBEAT_PATH.read_text()
        self.assertIn("'emergency': True", source)
        self.assertIn('screentra-player-emergency.py', source)


if __name__ == '__main__':
    unittest.main()
