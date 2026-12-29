#!/usr/bin/env python3
import importlib.util
import io
import json
import tempfile
import unittest
import urllib.error
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    'screentra_player_heartbeat_etag',
    ROOT / 'player-client/scripts/screentra-player-heartbeat.py',
)
heartbeat = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(heartbeat)


class _Headers(dict):
    def get(self, key, default=None):
        for candidate in (key, key.lower(), key.title(), 'ETag', 'Etag'):
            if candidate in self:
                return self[candidate]
        return default


class _Response:
    def __init__(self, payload, etag='"abc123"', status=200):
        self.payload = json.dumps(payload).encode('utf-8')
        self.headers = _Headers({'ETag': etag})
        self.status = status
        self.code = status

    def __enter__(self):
        return self

    def __exit__(self, *_args):
        return False

    def read(self, _limit):
        return self.payload


class HeartbeatEtagTests(unittest.TestCase):
    def test_sends_if_none_match_and_reuses_cached_body_on_304(self):
        payload = {
            'client_id': 'client-1',
            'display_index': 0,
            'assigned_layout_id': 'layout-1',
            'layout': {'id': 'layout-1', 'widgets': []},
            'orientation': 'normal',
        }
        seen = []

        def fake_urlopen(req, timeout=10):
            seen.append(req)
            inm = req.headers.get('If-none-match') or req.headers.get('If-None-Match')
            if inm:
                raise urllib.error.HTTPError(
                    req.full_url, 304, 'Not Modified', _Headers({'ETag': '"etag-1"'}), io.BytesIO(b'')
                )
            return _Response(payload, etag='"etag-1"')

        with tempfile.TemporaryDirectory() as temp:
            cache = Path(temp)
            with mock.patch.object(heartbeat, 'urlopen_ripley', side_effect=fake_urlopen):
                first = heartbeat.fetch_config('https://server.example:3000', 'client-1', cache)
                second = heartbeat.fetch_config('https://server.example:3000', 'client-1', cache)
            self.assertEqual(first['assigned_layout_id'], 'layout-1')
            self.assertEqual(second['assigned_layout_id'], 'layout-1')
            self.assertEqual(second['layout']['id'], 'layout-1')
            self.assertEqual(len(seen), 2)
            first_inm = seen[0].headers.get('If-none-match') or seen[0].headers.get('If-None-Match')
            second_inm = seen[1].headers.get('If-none-match') or seen[1].headers.get('If-None-Match')
            self.assertFalse(first_inm)
            self.assertEqual(second_inm, '"etag-1"')
            self.assertEqual((cache / 'client-config.etag').read_text(encoding='utf-8').strip(), '"etag-1"')
            self.assertEqual(
                json.loads((cache / 'assigned-layout-display-0.json').read_text())['id'],
                'layout-1',
            )

    def test_old_style_200_without_etag_still_writes_config(self):
        payload = {
            'client_id': 'client-1',
            'display_index': 0,
            'assigned_layout_id': 'layout-2',
            'layout': {'id': 'layout-2', 'widgets': []},
        }
        with tempfile.TemporaryDirectory() as temp:
            cache = Path(temp)
            with mock.patch.object(heartbeat, 'urlopen_ripley', return_value=_Response(payload, etag='')):
                data = heartbeat.fetch_config('https://server.example:3000', 'client-1', cache)
            self.assertEqual(data['assigned_layout_id'], 'layout-2')
            self.assertFalse((cache / 'client-config.etag').exists())


if __name__ == '__main__':
    unittest.main()
