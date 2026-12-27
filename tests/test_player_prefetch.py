#!/usr/bin/env python3
import hashlib
import importlib.util
import io
import json
import os
import tempfile
import threading
import unittest
from datetime import datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
PREFETCH_PATH = ROOT / 'player-client' / 'scripts' / 'screentra-player-prefetch.py'
RENDERER_PATH = ROOT / 'player-client' / 'scripts' / 'screentra-player-renderer.py'

prefetch_spec = importlib.util.spec_from_file_location('screentra_player_prefetch', PREFETCH_PATH)
prefetch = importlib.util.module_from_spec(prefetch_spec)
assert prefetch_spec.loader is not None
prefetch_spec.loader.exec_module(prefetch)

renderer_spec = importlib.util.spec_from_file_location('screentra_player_renderer_prefetch', RENDERER_PATH)
renderer = importlib.util.module_from_spec(renderer_spec)
assert renderer_spec.loader is not None
renderer_spec.loader.exec_module(renderer)


class TokenBucketTests(unittest.TestCase):
    def test_unlimited_when_rate_is_zero_or_none(self):
        slept = []
        bucket = prefetch.TokenBucket(0, sleeper=slept.append)
        bucket.consume(10_000_000)
        self.assertEqual(slept, [])
        bucket.set_rate(None)
        bucket.consume(10_000_000)
        self.assertEqual(slept, [])

    def test_limited_rate_sleeps_until_tokens_refill(self):
        clock = {'now': 0.0}
        slept = []

        def now():
            return clock['now']

        def sleeper(seconds):
            slept.append(seconds)
            clock['now'] += seconds

        bucket = prefetch.TokenBucket(100.0, now=now, sleeper=sleeper)
        bucket.tokens = 0.0
        bucket.consume(50)
        self.assertTrue(slept)
        self.assertGreaterEqual(sum(slept), 0.49)


class QuietWindowTests(unittest.TestCase):
    def test_same_day_window(self):
        self.assertTrue(prefetch.in_quiet_window(datetime(2026, 12, 27, 1, 30), '01:00', '03:00'))
        self.assertFalse(prefetch.in_quiet_window(datetime(2026, 12, 27, 3, 0), '01:00', '03:00'))
        self.assertFalse(prefetch.in_quiet_window(datetime(2026, 12, 27, 0, 59), '01:00', '03:00'))

    def test_window_crossing_midnight(self):
        self.assertTrue(prefetch.in_quiet_window(datetime(2026, 12, 27, 23, 0), '22:00', '06:00'))
        self.assertTrue(prefetch.in_quiet_window(datetime(2026, 12, 27, 5, 59), '22:00', '06:00'))
        self.assertFalse(prefetch.in_quiet_window(datetime(2026, 12, 27, 6, 0), '22:00', '06:00'))
        self.assertFalse(prefetch.in_quiet_window(datetime(2026, 12, 27, 12, 0), '22:00', '06:00'))

    def test_missing_bounds_are_never_quiet(self):
        self.assertFalse(prefetch.in_quiet_window(datetime(2026, 12, 27, 23, 0), None, '06:00'))
        self.assertEqual(
            prefetch.cap_mbps_for_now({'quiet_mbps': 8, 'normal_mbps': 2}, datetime(2026, 12, 27, 12, 0)),
            2.0,
        )
        self.assertEqual(
            prefetch.cap_mbps_for_now(
                {'start': '22:00', 'end': '06:00', 'quiet_mbps': 8, 'normal_mbps': 2},
                datetime(2026, 12, 27, 23, 0),
            ),
            8.0,
        )
        self.assertEqual(
            prefetch.cap_mbps_for_now(
                {'start': '22:00', 'end': '06:00', 'quiet_mbps': 8, 'normal_mbps': 0},
                datetime(2026, 12, 27, 12, 0),
            ),
            None,
        )


class _RangeHandler(BaseHTTPRequestHandler):
    payload = b''
    ranges = []

    def log_message(self, fmt, *args):
        return

    def do_GET(self):
        data = self.payload
        header = self.headers.get('Range')
        self.ranges.append(header)
        if header and header.startswith('bytes='):
            start_raw = header.split('=', 1)[1].split('-', 1)[0]
            start = int(start_raw or 0)
            body = data[start:]
            self.send_response(206)
            self.send_header('Content-Range', 'bytes %d-%d/%d' % (start, len(data) - 1, len(data)))
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        self.send_response(200)
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class DownloadAndCacheTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.cache_dir = self.root / 'cache'
        self.cache_dir.mkdir()
        self.media_root = self.root / 'media-cache'
        os.environ['SCREENTRA_MEDIA_CACHE_DIR'] = str(self.media_root)
        _RangeHandler.payload = b''
        _RangeHandler.ranges = []
        self.server = ThreadingHTTPServer(('127.0.0.1', 0), _RangeHandler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.base = 'http://127.0.0.1:%d' % self.server.server_address[1]

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        os.environ.pop('SCREENTRA_MEDIA_CACHE_DIR', None)
        os.environ.pop('SCREENTRA_MEDIA_CACHE_QUOTA_BYTES', None)
        self.temp.cleanup()

    def write_manifest(self, assets, version='v1'):
        payload = {
            'prefetch_assets': assets,
            'prefetch_manifest_version': version,
            'prefetch_quiet_window': {'quiet_mbps': 8, 'normal_mbps': 2},
        }
        (self.cache_dir / 'client-config.json').write_text(json.dumps(payload), encoding='utf-8')

    def test_range_resume_completes_a_partial_file(self):
        body = b'abcdefghijklmnopqrstuvwxyz012345'
        digest = hashlib.sha256(body).hexdigest()
        _RangeHandler.payload = body
        partial = prefetch.part_path(self.media_root, digest)
        partial.parent.mkdir(parents=True, exist_ok=True)
        partial.write_bytes(body[:10])
        asset = {
            'sha256': digest,
            'url': '/media/by-hash/' + digest,
            'size': len(body),
            'needed_by': '2026-12-27T10:00:00Z',
            'mime': 'application/octet-stream',
        }
        path = prefetch.download_asset(
            self.base,
            asset,
            self.media_root,
            prefetch.TokenBucket(0),
            urllib_opener,
        )
        self.assertEqual(path.read_bytes(), body)
        self.assertFalse(partial.exists())
        self.assertTrue(any(item and item.startswith('bytes=10-') for item in _RangeHandler.ranges))

    def test_hash_mismatch_deletes_the_file(self):
        body = b'good-bytes'
        digest = hashlib.sha256(body).hexdigest()
        _RangeHandler.payload = b'bad-bytes!'
        asset = {
            'sha256': digest,
            'url': '/media/by-hash/' + digest,
            'size': len(b'bad-bytes!'),
            'needed_by': '2026-12-27T10:00:00Z',
            'mime': 'application/octet-stream',
        }
        with self.assertRaises(ValueError):
            prefetch.download_asset(
                self.base,
                asset,
                self.media_root,
                prefetch.TokenBucket(0),
                urllib_opener,
            )
        self.assertFalse(prefetch.object_path(self.media_root, digest).exists())
        self.assertFalse(prefetch.part_path(self.media_root, digest).exists())

    def test_verified_hash_is_skipped(self):
        body = b'already-cached'
        digest = hashlib.sha256(body).hexdigest()
        target = prefetch.object_path(self.media_root, digest)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(body)
        self.write_manifest([{
            'sha256': digest,
            'url': '/media/by-hash/' + digest,
            'size': len(body),
            'needed_by': '2026-12-27T10:00:00Z',
            'mime': 'image/png',
            'path': '/uploads/images/cached.png',
        }])
        _RangeHandler.payload = b'should-not-download'
        status = prefetch.prefetch_once(self.base, self.cache_dir, opener=urllib_opener)
        self.assertEqual(status['ready'], 1)
        self.assertEqual(_RangeHandler.ranges, [])

    def test_lru_evicts_unprotected_assets_only(self):
        keep_body = b'keep-me-please'
        drop_body = b'drop-me-nowwww'
        keep = hashlib.sha256(keep_body).hexdigest()
        drop = hashlib.sha256(drop_body).hexdigest()
        for digest, body in ((keep, keep_body), (drop, drop_body)):
            path = prefetch.object_path(self.media_root, digest)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(body)
        os.utime(prefetch.object_path(self.media_root, drop), (1, 1))
        os.utime(prefetch.object_path(self.media_root, keep), (100, 100))
        quota = len(keep_body) + 1
        prefetch.evict_lru(self.media_root, [keep], quota)
        self.assertTrue(prefetch.object_path(self.media_root, keep).exists())
        self.assertFalse(prefetch.object_path(self.media_root, drop).exists())

    def test_quota_shortfall_keeps_needed_by_order(self):
        first = b'aaaa'
        second = b'bbbbb'
        first_hash = hashlib.sha256(first).hexdigest()
        second_hash = hashlib.sha256(second).hexdigest()
        bodies = {first_hash: first, second_hash: second}

        def opener(req, timeout=30):
            digest = req.full_url.rsplit('/', 1)[-1]
            return io.BytesIO(bodies[digest])

        self.write_manifest([
            {
                'sha256': first_hash,
                'url': '/media/by-hash/' + first_hash,
                'size': len(first),
                'needed_by': '2026-12-27T10:00:00Z',
                'mime': 'image/png',
            },
            {
                'sha256': second_hash,
                'url': '/media/by-hash/' + second_hash,
                'size': len(second),
                'needed_by': '2026-12-27T12:00:00Z',
                'mime': 'image/png',
            },
        ])
        os.environ['SCREENTRA_MEDIA_CACHE_QUOTA_BYTES'] = str(len(first) + 2)
        status = prefetch.prefetch_once(self.base, self.cache_dir, opener=opener, quota=len(first) + 2)
        self.assertEqual(status['ready'], 1)
        self.assertTrue(prefetch.object_path(self.media_root, first_hash).exists())
        self.assertFalse(prefetch.object_path(self.media_root, second_hash).exists())
        self.assertIn('shortfall', status['last_error'] or '')

    def test_older_server_without_prefetch_assets_stays_idle(self):
        (self.cache_dir / 'client-config.json').write_text(json.dumps({'assigned_layout_id': 'x'}), encoding='utf-8')
        status = prefetch.prefetch_once(self.base, self.cache_dir, opener=urllib_opener)
        self.assertEqual(status['total'], 0)
        self.assertEqual(status['ready'], 0)


class RendererFallbackTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.cache_dir = self.root / 'cache'
        self.cache_dir.mkdir()
        self.media_root = self.root / 'media-cache'
        os.environ['SCREENTRA_MEDIA_CACHE_DIR'] = str(self.media_root)

    def tearDown(self):
        os.environ.pop('SCREENTRA_MEDIA_CACHE_DIR', None)
        self.temp.cleanup()

    def test_cached_upload_maps_to_local_media_and_falls_back(self):
        body = b'png-bytes'
        digest = hashlib.sha256(body).hexdigest()
        target = prefetch.object_path(self.media_root, digest)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(body)
        (self.cache_dir / 'client-config.json').write_text(json.dumps({
            'prefetch_assets': [{
                'sha256': digest,
                'url': '/media/by-hash/' + digest,
                'size': len(body),
                'needed_by': '2026-12-27T10:00:00Z',
                'mime': 'image/png',
                'path': '/uploads/images/hero.png',
            }],
            'prefetch_manifest_version': 'abc',
        }), encoding='utf-8')
        prefetch.write_index(self.media_root, prefetch.load_merged_manifest(self.cache_dir))
        self.assertEqual(
            prefetch.renderer_asset_url('/uploads/images/hero.png', self.cache_dir, 'https://signage.example'),
            '/media-cache/' + digest,
        )
        self.assertEqual(
            prefetch.renderer_asset_url('/uploads/images/missing.png', self.cache_dir, 'https://signage.example'),
            'https://signage.example/uploads/images/missing.png',
        )
        self.assertIn('cachedMediaIndex', renderer.PLAYER_HTML)
        self.assertIn('/media-cache/', renderer.PLAYER_HTML)
        self.assertEqual(
            renderer.resolve_cached_asset_url('/uploads/images/hero.png', self.cache_dir, 'https://signage.example'),
            '/media-cache/' + digest,
        )
        self.assertEqual(
            renderer.resolve_cached_asset_url('/uploads/images/missing.png', self.cache_dir, 'https://signage.example'),
            'https://signage.example/uploads/images/missing.png',
        )


def urllib_opener(req, timeout=30):
    import urllib.request
    return urllib.request.urlopen(req, timeout=timeout)


if __name__ == '__main__':
    unittest.main()
