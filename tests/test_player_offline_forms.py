"""Offline interactive forms on the player client: durable spool, record pinning, flush, runtime cache, boot POST."""
import fcntl
import importlib.util
import json
import os
import tempfile
import threading
import unittest
import urllib.request
import uuid
from pathlib import Path
from unittest import mock

MODULE_PATH = Path(__file__).resolve().parents[1] / 'player-client' / 'scripts' / 'screentra-player-renderer.py'
spec = importlib.util.spec_from_file_location('screentra_player_renderer_offline_forms', MODULE_PATH)
renderer = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(renderer)
OfflineSpool = renderer.OfflineSpool
PLAYER_JS = Path(__file__).resolve().parents[1] / 'static' / 'js' / 'player.js'


class Clock:
    def __init__(self, value=1_000_000.0):
        self.value = value

    def __call__(self):
        return self.value


def rec(**extra):
    return {'id': str(uuid.uuid4()), **extra}


class OfflineSpoolTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name) / 'spool'
        self.clock = Clock()
        self.q = OfflineSpool(self.root, clock=self.clock)

    def tearDown(self):
        self.tmp.cleanup()

    def test_defaults_are_5000_records_and_14_days(self):
        self.assertEqual(self.q.max_records, 5000)
        self.assertEqual(self.q.max_age_seconds, 14 * 24 * 3600)

    def test_records_are_private_files_that_survive_a_restart(self):
        self.q.enqueue(rec())
        path, _ = self.q.pending()[0]
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.q.records_dir.stat().st_mode & 0o777, 0o700)
        self.assertEqual(self.root.stat().st_mode & 0o777, 0o700)
        self.assertEqual(OfflineSpool(self.root).count(), 1)

    def test_invalid_id_and_oversize_records_are_refused(self):
        with self.assertRaises(ValueError):
            self.q.enqueue({'id': 'not-a-uuid'})
        with self.assertRaises(ValueError):
            self.q.enqueue(rec(x='x' * (128 * 1024)))
        self.assertEqual(self.q.count(), 0)

    def test_same_uuid_is_kept_once(self):
        rid = str(uuid.uuid4())
        self.assertEqual(self.q.enqueue({'id': rid})['status'], 'queued')
        self.assertEqual(self.q.enqueue({'id': rid.upper()})['status'], 'duplicate')
        self.assertEqual(self.q.count(), 1)

    def test_order_is_enqueue_order_within_one_millisecond(self):
        for n in range(5):
            self.q.enqueue(rec(n=n))
        self.assertEqual([e['record']['n'] for _, e in self.q.pending()], [0, 1, 2, 3, 4])

    def test_count_cap_drops_the_oldest_and_counts_drops(self):
        q = OfflineSpool(self.root, max_records=5, clock=self.clock)
        for n in range(7):
            q.enqueue(rec(n=n))
        self.assertEqual([e['record']['n'] for _, e in q.pending()], [2, 3, 4, 5, 6])
        self.assertEqual(OfflineSpool(self.root, clock=self.clock).stats()['dropped_total'], 2)

    def test_age_cap_drops_records_older_than_14_days(self):
        self.q.enqueue(rec(n='old'))
        self.clock.value += 14 * 24 * 3600 - 1
        self.q.enqueue(rec(n='new'))
        self.clock.value += 2
        self.assertEqual(self.q.prune(), 1)
        self.assertEqual([e['record']['n'] for _, e in self.q.pending()], ['new'])

    def test_corrupt_files_are_moved_aside(self):
        self.q._ensure_dirs()
        (self.q.records_dir / '0000000000001-bad.json').write_text('{')
        self.assertEqual(self.q.pending(), [])
        self.assertEqual([p.name for p in self.q.rejected_dir.iterdir()], ['0000000000001-bad.json.corrupt'])

    def test_flush_sends_oldest_first_and_counts_duplicates(self):
        records = [rec(n=n) for n in range(3)]
        for r in records:
            self.q.enqueue(r)
        seen = []

        def send(r):
            seen.append(r['id'])
            return 200, ({'status': 'duplicate'} if len(seen) == 2 else {'status': 'saved'})
        result = self.q.flush(send)
        self.assertEqual(seen, [r['id'] for r in records])
        self.assertEqual((result['sent'], result['duplicates'], result['remaining']), (3, 1, 0))

    def test_permanent_rejections_are_kept_aside_and_transient_failures_stop(self):
        self.q.enqueue(rec())
        self.assertEqual(self.q.flush(lambda r: (422, {'error': 'bad'}))['rejected'], 1)
        self.assertEqual(self.q.count(), 0)
        self.assertEqual(len(list(self.q.rejected_dir.iterdir())), 1)
        for status in (None, 401, 503):
            self.q.enqueue(rec())
            self.q.enqueue(rec())
            calls = []
            out = self.q.flush(lambda r: (calls.append(1), (status, None))[1])
            self.assertEqual((out['deferred'], len(calls), self.q.count()), (1, 1, 2), status)
            for path, _ in self.q.pending():
                self.q.remove(path)

    def test_a_raising_sender_is_a_network_error(self):
        self.q.enqueue(rec())
        out = self.q.flush(lambda r: (_ for _ in ()).throw(RuntimeError('boom')))
        self.assertEqual((out['stopped_reason'], out['remaining']), ('network_error', 1))

    def test_rejected_directory_is_capped(self):
        self.q.REJECTED_MAX = 3
        for _ in range(5):
            self.q.enqueue(rec())
            path, _ = self.q.pending()[0]
            self.q.reject(path, 409, 'x' * 5000)
        files = sorted(self.q.rejected_dir.iterdir())
        self.assertEqual(len(files), 3)
        self.assertEqual(len(json.loads(files[-1].read_text())['rejected_body']), 2000)

    def test_a_concurrent_flush_is_skipped(self):
        self.q.enqueue(rec())
        with open(self.root / '.flush.lock', 'a+b') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.assertEqual(self.q.flush(lambda r: (200, {}))['stopped_reason'], 'locked')
        self.assertEqual(self.q.flush(lambda r: (200, {}))['sent'], 1)


class RecordPinningTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.cache = Path(self.tmp.name) / 'cache'
        self.cache.mkdir()
        self.layout = {'id': 'L1', 'widgets': [], 'data_capture': {'table_id': 'T1', 'schema_version': 3, 'fields': []}}
        (self.cache / 'assigned-layout-display-1.json').write_text(json.dumps(self.layout))
        (self.cache / 'display-1.json').write_text(json.dumps({'active_layout_id': 'L1', 'active_layout_revision': 7}))

    def tearDown(self):
        self.tmp.cleanup()

    def test_record_is_pinned_to_client_display_revision_and_schema(self):
        rid = str(uuid.uuid4())
        r = renderer._normalize_offline_record({'id': rid, 'client_id': 'spoofed', 'layout_id': 'L1', 'values': {'a': 'b'}, 'extra': 1}, 'client-1', 1, self.cache)
        self.assertEqual(r['client_id'], 'client-1')
        self.assertEqual(r['display_index'], 1)
        self.assertEqual(r['layout_revision'], 7)
        self.assertEqual(r['schema_version'], 3)
        self.assertNotIn('extra', r)
        self.assertTrue(r['collected_at'])

    def test_explicit_pins_from_the_page_win(self):
        r = renderer._normalize_offline_record({'id': str(uuid.uuid4()), 'layout_id': 'L1', 'values': {}, 'layout_revision': 5, 'schema_version': 2}, 'c', 1, self.cache)
        self.assertEqual((r['layout_revision'], r['schema_version']), (5, 2))

    def test_widget_values_for_several_destinations_survive_the_spool(self):
        wv = {'w-1': 'Ada', 'w-2': ['a', 'b']}
        r = renderer._normalize_offline_record({'id': str(uuid.uuid4()), 'layout_id': 'L1', 'values': {}, 'widget_values': wv}, 'c', 1, self.cache)
        self.assertEqual(r['widget_values'], wv)
        r = renderer._normalize_offline_record({'id': str(uuid.uuid4()), 'layout_id': 'L1', 'values': {}, 'widget_values': 'nope'}, 'c', 1, self.cache)
        self.assertNotIn('widget_values', r)
        r = renderer._normalize_offline_record({'id': str(uuid.uuid4()), 'layout_id': 'L1', 'values': {}, 'widget_values': {str(i): 1 for i in range(501)}}, 'c', 1, self.cache)
        self.assertNotIn('widget_values', r, 'an oversize map is dropped, not stored')

    def test_other_layouts_get_no_guessed_pin(self):
        r = renderer._normalize_offline_record({'id': str(uuid.uuid4()), 'layout_id': 'OTHER', 'values': {}}, 'c', 1, self.cache)
        self.assertNotIn('layout_revision', r)
        self.assertNotIn('schema_version', r)

    def test_bad_records_are_refused(self):
        for payload in (None, [], {'id': 'x', 'layout_id': 'L1', 'values': {}}, {'id': str(uuid.uuid4()), 'layout_id': '', 'values': {}},
                        {'id': str(uuid.uuid4()), 'layout_id': 'L1', 'values': []}):
            with self.assertRaises(ValueError):
                renderer._normalize_offline_record(payload, 'c', 0, self.cache)

    def test_cached_layout_gets_the_revision_pin_like_the_live_player(self):
        pinned = renderer._layout_with_capture_pin(self.layout, self.cache, 1)
        self.assertEqual(pinned['data_capture']['layout_revision'], 7)
        self.assertNotIn('layout_revision', self.layout['data_capture'])
        (self.cache / 'display-1.json').write_text(json.dumps({'active_layout_id': 'OTHER', 'active_layout_revision': 9}))
        self.assertNotIn('layout_revision', renderer._layout_with_capture_pin(self.layout, self.cache, 1)['data_capture'])


class AcceptAndFlushTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.cache = Path(self.tmp.name) / 'cache'
        self.cache.mkdir()
        self.env = mock.patch.dict(os.environ, {'RIPLEY_OFFLINE_SPOOL_DIR': str(Path(self.tmp.name) / 'spool'), 'RIPLEY_CLIENT_ID': 'client-1'})
        self.env.start()
        self.payload = {'id': str(uuid.uuid4()), 'layout_id': 'L1', 'values': {'name': 'A'}}

    def tearDown(self):
        self.env.stop()
        self.tmp.cleanup()

    def patches(self, reachable, send=None):
        stack = [mock.patch.object(renderer, '_live_player_url', return_value='https://srv:3000'),
                 mock.patch.object(renderer, '_server_reachable', return_value=reachable)]
        if send is not None:
            stack.append(mock.patch.object(renderer, '_send_record', side_effect=send))
        return stack

    def run_with(self, patches, fn):
        for p in patches:
            p.start()
        try:
            return fn()
        finally:
            for p in reversed(patches):
                p.stop()

    def test_offline_submit_is_queued_and_reported_as_saved_to_the_page(self):
        status, body = self.run_with(self.patches(False), lambda: renderer._accept_offline_record(self.payload, self.cache, 0))
        self.assertEqual((status, body['status'], body['offline']), (200, 'queued', True))
        self.assertEqual(renderer._offline_spool().count(), 1)
        self.assertTrue(str(renderer._offline_spool().root).endswith('spool'))

    def test_online_submit_goes_straight_through(self):
        sent = []
        status, body = self.run_with(self.patches(True, lambda *a, **k: (sent.append(a[2]), (200, {'status': 'saved'}))[1]),
                                     lambda: renderer._accept_offline_record(self.payload, self.cache, 0))
        self.assertEqual((status, body['status']), (200, 'saved'))
        self.assertEqual(sent[0]['client_id'], 'client-1')
        self.assertEqual(renderer._offline_spool().count(), 0)

    def test_online_validation_errors_reach_the_form_and_are_not_spooled(self):
        status, body = self.run_with(self.patches(True, lambda *a, **k: (422, {'errors': [{'key': 'name'}]})),
                                     lambda: renderer._accept_offline_record(self.payload, self.cache, 0))
        self.assertEqual(status, 422)
        self.assertEqual(renderer._offline_spool().count(), 0)

    def test_server_errors_while_online_are_spooled(self):
        status, body = self.run_with(self.patches(True, lambda *a, **k: (503, None)),
                                     lambda: renderer._accept_offline_record(self.payload, self.cache, 0))
        self.assertEqual((status, body['status']), (200, 'queued'))
        self.assertEqual(renderer._offline_spool().count(), 1)

    def test_flush_waits_while_offline_and_sends_with_a_fresh_capability_when_back(self):
        self.run_with(self.patches(False), lambda: renderer._accept_offline_record(self.payload, self.cache, 2))
        with mock.patch.object(renderer, '_send_record') as send:
            out = self.run_with(self.patches(False), lambda: renderer._offline_flush_once(self.cache))
            send.assert_not_called()
        self.assertEqual(out['stopped_reason'], 'offline')
        calls = []

        def fake_send(server, client_id, record, cache_dir, timeout=6.0, fresh=False):
            calls.append((record['id'], record['display_index'], fresh))
            return 200, {'status': 'saved'}
        out = self.run_with(self.patches(True, fake_send), lambda: renderer._offline_flush_once(self.cache))
        self.assertEqual(out['sent'], 1)
        self.assertEqual(calls, [(self.payload['id'], 2, True)])
        self.assertEqual(renderer._offline_spool().count(), 0)

    def test_replay_after_a_lost_answer_is_a_server_duplicate(self):
        self.run_with(self.patches(False), lambda: renderer._accept_offline_record(self.payload, self.cache, 0))
        self.run_with(self.patches(False), lambda: renderer._accept_offline_record(dict(self.payload), self.cache, 0))
        self.assertEqual(renderer._offline_spool().count(), 1)
        out = self.run_with(self.patches(True, lambda *a, **k: (200, {'status': 'duplicate'})), lambda: renderer._offline_flush_once(self.cache))
        self.assertEqual((out['sent'], out['duplicates']), (1, 1))

    def test_send_record_refreshes_the_capability_once_on_401(self):
        tokens = iter(['old-capability', 'new-capability'])
        posted = []
        renderer._SPOOL_CAPABILITIES.forget(0)
        with mock.patch.object(renderer, '_fetch_player_capability', side_effect=lambda *a: next(tokens)), \
                mock.patch.object(renderer, '_post_record', side_effect=lambda s, r, cap, t: (posted.append(cap), (401, {}) if cap == 'old-capability' else (200, {'status': 'saved'}))[1]):
            status, _ = renderer._send_record('https://srv', 'client-1', {'id': 'x', 'display_index': 0}, self.cache)
        self.assertEqual(status, 200)
        self.assertEqual(posted, ['old-capability', 'new-capability'])


class HandlerTests(unittest.TestCase):
    """The real HTTP handler on an ephemeral loopback port."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.cache = Path(self.tmp.name) / 'cache'
        self.cache.mkdir()
        (self.cache / 'assigned-layout-display-0.json').write_text(json.dumps({'id': 'L1', 'widgets': [], 'data_capture': {'table_id': 'T', 'schema_version': 1}}))
        (self.cache / 'display-0.json').write_text(json.dumps({'active_layout_id': 'L1', 'active_layout_revision': 4}))
        self.env = mock.patch.dict(os.environ, {'RIPLEY_OFFLINE_SPOOL_DIR': str(Path(self.tmp.name) / 'spool'), 'RIPLEY_CLIENT_ID': 'client-1', 'RIPLEY_DISPLAY_INDEX': '0'})
        self.env.start()
        self.offline = mock.patch.object(renderer, '_live_player_url', return_value=None)
        self.offline.start()
        renderer.Handler.cache_dir = self.cache
        self.server = renderer.ThreadingHTTPServer(('127.0.0.1', 0), renderer.Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.base = f'http://127.0.0.1:{self.server.server_port}'

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.offline.stop()
        self.env.stop()
        self.tmp.cleanup()

    def get(self, path):
        try:
            with urllib.request.urlopen(self.base + path, timeout=5) as r:
                return r.status, r.read().decode()
        except urllib.error.HTTPError as exc:
            return exc.code, exc.read().decode()

    def post(self, path, payload, origin=None):
        headers = {'Content-Type': 'application/json'}
        if origin:
            headers['Origin'] = origin
        req = urllib.request.Request(self.base + path, data=json.dumps(payload).encode(), method='POST', headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=5) as r:
                return r.status, json.loads(r.read())
        except urllib.error.HTTPError as exc:
            return exc.code, json.loads(exc.read() or b'{}')

    def test_submit_from_the_cached_page_is_spooled_on_disk(self):
        rid = str(uuid.uuid4())
        status, body = self.post('/api/data/submit', {'id': rid, 'layout_id': 'L1', 'values': {'a': 1}}, origin=self.base)
        self.assertEqual((status, body['status']), (200, 'queued'))
        status, stats = self.get('/api/offline/status')
        self.assertEqual(json.loads(stats)['pending'], 1)
        record = renderer._offline_spool().pending()[0][1]['record']
        self.assertEqual((record['layout_revision'], record['schema_version'], record['display_index']), (4, 1, 0))

    def test_handoff_endpoint_and_cross_origin_refusal(self):
        status, body = self.post('/api/offline/handoff', {'id': str(uuid.uuid4()), 'layout_id': 'L1', 'values': {}}, origin=self.base)
        self.assertEqual(status, 200)
        status, _ = self.post('/api/offline/handoff', {'id': str(uuid.uuid4()), 'layout_id': 'L1', 'values': {}}, origin='https://evil.example')
        self.assertEqual(status, 403)
        status, body = self.post('/api/data/submit', {'id': 'nope', 'layout_id': 'L1', 'values': {}}, origin=self.base)
        self.assertEqual(status, 400)

    def test_handoff_page_and_cached_page(self):
        status, html = self.get('/offline-handoff')
        self.assertEqual(status, 200)
        self.assertIn("/api/offline/handoff", html)
        self.assertIn("history.replaceState(null,'','/offline-handoff')", html)
        self.assertIn("location.replace('/cached?thanks='", html)
        status, html = self.get('/cached?thanks=1')
        self.assertEqual(status, 200)
        self.assertIn('/assets/runtime/player-embed.js', html)
        self.assertIn('const cachedClientId=(typeof "client-1"', html)

    def test_cached_layout_carries_the_revision_pin(self):
        status, body = self.get('/assigned-layout.json')
        self.assertEqual(json.loads(body)['data_capture']['layout_revision'], 4)

    def test_runtime_embed_needs_a_cached_runtime(self):
        self.assertEqual(self.get('/assets/runtime/player-embed.js')[0], 404)
        runtime = renderer._player_runtime_path(self.cache)
        runtime.parent.mkdir(parents=True)
        runtime.write_text(PLAYER_JS.read_text())
        status, js = self.get('/assets/runtime/player-embed.js')
        self.assertEqual(status, 200)
        self.assertTrue(js.startswith('window.SCREENTRA_PLAYER_EMBED=true;\n(function(){\n'))
        runtime.write_text('function buildWidgetHTML(){}')
        self.assertEqual(self.get('/assets/runtime/player-embed.js')[0], 404)


class RuntimeAndBootTests(unittest.TestCase):
    def test_server_player_js_carries_the_runtime_markers(self):
        text = PLAYER_JS.read_text()
        for marker in renderer.PLAYER_RUNTIME_MARKERS:
            self.assertIn(marker, text)

    def test_runtime_refresh_keeps_only_a_valid_player_runtime(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp)

            class Resp:
                def __init__(self, data): self.data, self.status = data, 200
                def read(self, n): return self.data[:n]
                def __enter__(self): return self
                def __exit__(self, *a): return False
            good = PLAYER_JS.read_bytes()
            with mock.patch.object(renderer, '_server_tls_context', return_value=None), \
                    mock.patch.object(renderer.urllib.request, 'urlopen', return_value=Resp(b'<html>login</html>')):
                self.assertFalse(renderer._refresh_player_runtime(cache, 'https://srv'))
            self.assertFalse(renderer._player_runtime_path(cache).exists())
            with mock.patch.object(renderer, '_server_tls_context', return_value=None), \
                    mock.patch.object(renderer.urllib.request, 'urlopen', return_value=Resp(good)):
                self.assertTrue(renderer._refresh_player_runtime(cache, 'https://srv'))
            self.assertEqual(renderer._player_runtime_path(cache).read_bytes(), good)

    def test_boot_post_page_keeps_the_capability_out_of_the_url(self):
        cap = 'eyJ0eXAiOiJwbGF5ZXIifQ.c2ln'
        html = renderer._live_player_boot_post_html('https://srv:3000', 'DP-1', 'client 1', cap, 'http://127.0.0.1:3900/')
        self.assertIn('method="post"', html)
        self.assertIn('action="https://srv:3000/player.html?display=DP-1&amp;client_id=client%201"', html)
        self.assertIn(f'name="player_capability" value="{cap}"', html)
        self.assertIn('name="renderer_url" value="http://127.0.0.1:3900/"', html)
        self.assertNotIn('#player_capability', html)
        self.assertNotIn('?player_capability', html)
        self.assertIn('content="no-referrer"', html)
        hostile = renderer._live_player_boot_post_html('https://srv', 'DP-1', None, '"><script>x</script>', None)
        self.assertNotIn('<script>x', hostile)

    def test_boot_post_support_is_detected_from_the_served_page(self):
        class Resp:
            def __init__(self, data): self.data = data
            def read(self, n): return self.data[:n]
            def __enter__(self): return self
            def __exit__(self, *a): return False
        page = (Path(__file__).resolve().parents[1] / 'static' / 'player.html').read_bytes()
        renderer._BOOT_POST_SUPPORT.clear()
        with mock.patch.object(renderer, '_server_tls_context', return_value=None), \
                mock.patch.object(renderer.urllib.request, 'urlopen', return_value=Resp(page)):
            self.assertTrue(renderer._server_supports_boot_post('https://new'))
        with mock.patch.object(renderer, '_server_tls_context', return_value=None), \
                mock.patch.object(renderer.urllib.request, 'urlopen', return_value=Resp(b'<html><script src="/js/player.js"></script></html>')):
            self.assertFalse(renderer._server_supports_boot_post('https://old'))


if __name__ == '__main__':
    unittest.main()
