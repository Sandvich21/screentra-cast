#!/usr/bin/env python3
import gzip
import importlib.util
import io
import json
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]


def load_module(name, relative):
    spec = importlib.util.spec_from_file_location(name, ROOT / relative)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


diagnostics = load_module(
    'screentra_player_diagnostics_test',
    'player-client/scripts/screentra-player-diagnostics.py',
)
actor = load_module(
    'screentra_player_actor_diagnostics_test',
    'player-client/scripts/screentra-player-actor.py',
)
heartbeat = load_module(
    'screentra_player_heartbeat_diagnostics_test',
    'player-client/scripts/screentra-player-heartbeat.py',
)


class SecretRedactionTests(unittest.TestCase):
    def test_redacts_headers_tokens_urls_and_json_fields(self):
        raw = '\n'.join([
            'X-Client-Token: super-secret-client-token-value',
            'X-SCREENTRA-CLIENT-TOKEN: another-client-token-value-32b',
            'Authorization: Bearer abc.def.ghi-secret',
            'Cookie: session=cookie-secret-value; theme=dark',
            'password=hunter2 secret=s3cr3t api_key=live-key-123',
            '{"client_token":"json-client-token","session":"json-session","pairing_code":"123456"}',
            'https://signage.example/api?token=query-token-value&ok=1',
            'client_token=plain-token-value',
        ])
        redacted, count = diagnostics.redact_secrets(raw)
        self.assertGreaterEqual(count, 8)
        for secret in (
            'super-secret-client-token-value',
            'another-client-token-value-32b',
            'abc.def.ghi-secret',
            'cookie-secret-value',
            'hunter2',
            's3cr3t',
            'live-key-123',
            'json-client-token',
            'json-session',
            'query-token-value',
            'plain-token-value',
        ):
            self.assertNotIn(secret, redacted)
        self.assertIn('[REDACTED]', redacted)


class LogCollectionAndBundleTests(unittest.TestCase):
    def test_collects_bounded_tails_and_missing_sources_degrade(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            log_path = root / 'heartbeat.log'
            log_path.write_text('\n'.join(f'line-{i} token=should-not-leak-{i}' for i in range(1200)), encoding='utf-8')
            sources, warnings = diagnostics.collect_log_sources(root / 'cache', extra_roots=[log_path])
            extra = next(item for item in sources if item['name'] == 'extra-heartbeat.log')
            self.assertLessEqual(len(extra['text'].splitlines()), diagnostics.MAX_LOG_LINES)
            self.assertLessEqual(len(extra['text'].encode('utf-8')), diagnostics.MAX_LOG_BYTES)
            self.assertTrue(any('unavailable' in warning for warning in warnings))

    def test_bundle_redacts_before_compression_and_stays_bounded(self):
        secret = 'bundle-client-token-do-not-leak'
        sources = [{
            'name': 'actor-journal',
            'origin': 'test',
            'text': f'Authorization: Bearer {secret}\n' + ('ok\n' * 20),
        }]
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp) / 'cache'
            cache.mkdir()
            packed = diagnostics.build_diagnostics_bundle(
                cache,
                client_id='client-a',
                sources=sources,
                warnings=['kiosk-log unavailable'],
            )
        self.assertLessEqual(packed['size_bytes'], diagnostics.MAX_BUNDLE_BYTES)
        self.assertGreater(packed['redaction_count'], 0)
        self.assertFalse(diagnostics.bundle_contains_secret(packed['bundle'], secret))
        self.assertEqual(packed['bundle'][:2], b'\x1f\x8b')
        with tarfile.open(fileobj=io.BytesIO(packed['bundle']), mode='r:gz') as archive:
            names = archive.getnames()
        self.assertIn('metadata.json', names)
        self.assertTrue(any(name.startswith('logs/') for name in names))

    def test_upload_posts_gzip_with_client_token_and_command_id(self):
        captured = {}

        class FakeResponse:
            status = 200

            def read(self, _maximum):
                return json.dumps({'bundle_id': 'bundle-123', 'size_bytes': 12}).encode('utf-8')

            def __enter__(self):
                return self

            def __exit__(self, *_args):
                return False

        def opener(request, timeout=30):
            captured['url'] = request.full_url
            captured['headers'] = dict(request.header_items())
            captured['body'] = request.data
            captured['timeout'] = timeout
            return FakeResponse()

        with tempfile.TemporaryDirectory() as tmp:
            install = Path(tmp)
            cache = install / 'cache'
            cache.mkdir()
            (install / 'client-auth-token').write_text('t' * 32, encoding='utf-8')
            bundle = gzip.compress(b'redacted')
            result = diagnostics.upload_diagnostics_bundle(
                'https://127.0.0.1:3000',
                'client-a',
                cache,
                bundle,
                command_id='cmd-99',
                opener=opener,
            )
        self.assertEqual(result['bundle_id'], 'bundle-123')
        self.assertIn('/api/clients/client-a/diagnostics-bundle?command_id=cmd-99', captured['url'])
        header_map = {key.lower(): value for key, value in captured['headers'].items()}
        self.assertEqual(header_map.get('x-screentra-client-token'), 't' * 32)
        self.assertEqual(captured['body'][:2], b'\x1f\x8b')


class ClearCacheTests(unittest.TestCase):
    def test_clear_cache_preserves_identity_and_credentials(self):
        with tempfile.TemporaryDirectory() as tmp:
            install = Path(tmp)
            cache = install / 'cache'
            cache.mkdir()
            (install / 'client-auth-token').write_text('keep-token', encoding='utf-8')
            (install / 'server').write_text('https://signage.example', encoding='utf-8')
            (install / 'servers.json').write_text('["https://signage.example"]', encoding='utf-8')
            (install / 'screentra-cast-signage-ca.crt').write_text('ca', encoding='utf-8')
            (install / 'client-id').write_text('client-a', encoding='utf-8')
            (install / 'config.json').write_text('{}', encoding='utf-8')
            (cache / 'pending-command.json').write_text('{"action":"clear_cache"}', encoding='utf-8')
            (cache / 'command-result.json').write_text('{}', encoding='utf-8')
            (cache / 'assigned-layout.json').write_text('{"id":"layout"}', encoding='utf-8')
            fonts = cache / 'fonts'
            fonts.mkdir()
            (fonts / 'cached.woff2').write_bytes(b'font-bytes')
            media = cache / 'media'
            media.mkdir()
            (media / 'clip.mp4').write_bytes(b'video-bytes')

            removed = diagnostics.clear_player_cache(cache)
            self.assertGreaterEqual(removed['files'], 2)
            self.assertTrue((install / 'client-auth-token').is_file())
            self.assertTrue((install / 'server').is_file())
            self.assertTrue((install / 'servers.json').is_file())
            self.assertTrue((install / 'screentra-cast-signage-ca.crt').is_file())
            self.assertTrue((install / 'client-id').is_file())
            self.assertTrue((install / 'config.json').is_file())
            self.assertTrue((cache / 'pending-command.json').is_file())
            self.assertTrue((cache / 'command-result.json').is_file())
            self.assertFalse((cache / 'assigned-layout.json').exists())
            self.assertFalse((fonts / 'cached.woff2').exists())
            self.assertFalse((media / 'clip.mp4').exists())
            self.assertEqual((install / 'client-auth-token').read_text(encoding='utf-8'), 'keep-token')


class RemoteActionContractTests(unittest.TestCase):
    def test_actor_and_heartbeat_advertise_diagnostics_actions(self):
        self.assertIn('pull_logs', actor.ALLOWED_CLIENT_COMMAND_ACTIONS)
        self.assertIn('clear_cache', actor.ALLOWED_CLIENT_COMMAND_ACTIONS)
        self.assertIn('pull_logs', heartbeat.SUPPORTED_REMOTE_ACTIONS)
        self.assertIn('clear_cache', heartbeat.SUPPORTED_REMOTE_ACTIONS)
        self.assertNotEqual('refresh_cache', 'clear_cache')

    def test_actor_pull_logs_uses_diagnostics_helper(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp) / 'cache'
            cache.mkdir()
            fake = {
                'message': 'uploaded diagnostics bundle bundle-1',
                'bundle_id': 'bundle-1',
                'size_bytes': 42,
                'included_sources': ['actor-journal'],
                'redaction_count': 2,
                'warnings': [],
                'sha256': 'abc',
            }
            with mock.patch.object(actor._DIAGNOSTICS, 'pull_logs', return_value=fake):
                result = actor.execute(
                    'pull_logs',
                    {},
                    {'server': 'https://127.0.0.1:3000', 'client_id': 'client-a', 'cache_dir': str(cache), 'command_id': 'cmd-1'},
                )
        self.assertTrue(result['ok'])
        self.assertEqual(result['bundle_id'], 'bundle-1')
        self.assertEqual(result['redaction_count'], 2)


if __name__ == '__main__':
    unittest.main()
