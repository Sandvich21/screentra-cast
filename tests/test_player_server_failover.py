#!/usr/bin/env python3
import importlib.util
import json
import os
import socket
import ssl
import subprocess
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]


def _load(name, relative):
    spec = importlib.util.spec_from_file_location(name, ROOT / relative)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


heartbeat = _load(
    'screentra_player_heartbeat_failover',
    'player-client/scripts/screentra-player-heartbeat.py',
)
renderer = _load(
    'screentra_player_renderer_failover',
    'player-client/scripts/screentra-player-renderer.py',
)
actor = _load(
    'screentra_player_actor_failover',
    'player-client/scripts/screentra-player-actor.py',
)


def _free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


def _openssl(*args):
    subprocess.run(['openssl', *args], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def _write_ca_and_server_cert(directory: Path, name: str):
    ca_key = directory / f'{name}-ca.key'
    ca_crt = directory / f'{name}-ca.crt'
    server_key = directory / f'{name}-server.key'
    server_csr = directory / f'{name}-server.csr'
    server_crt = directory / f'{name}-server.crt'
    ext = directory / f'{name}-server.ext'
    _openssl('req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-keyout', str(ca_key),
             '-out', str(ca_crt), '-days', '1', '-subj', f'/CN=Screentra Test CA {name}')
    _openssl('req', '-newkey', 'rsa:2048', '-nodes', '-keyout', str(server_key),
             '-out', str(server_csr), '-subj', '/CN=127.0.0.1')
    ext.write_text('subjectAltName=IP:127.0.0.1,DNS:localhost\n', encoding='utf-8')
    _openssl('x509', '-req', '-in', str(server_csr), '-CA', str(ca_crt), '-CAkey', str(ca_key),
             '-CAcreateserial', '-out', str(server_crt), '-days', '1', '-extfile', str(ext))
    return ca_crt, server_crt, server_key


class _RegisterHandler(BaseHTTPRequestHandler):
    def do_POST(self):
        length = int(self.headers.get('Content-Length', '0') or 0)
        body = self.rfile.read(length) if length else b''
        self.server.requests.append(json.loads(body.decode('utf-8') or '{}'))
        if self.server.fail:
            self.send_error(503, 'unavailable')
            return
        payload = {
            'id': 'client-1',
            'theme': 'midnight',
            'next_checkin_seconds': 30,
            'servers': list(self.server.servers),
        }
        raw = json.dumps(payload).encode('utf-8')
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def log_message(self, format, *args):
        return


class _HttpsRegisterServer:
    def __init__(self, cert: Path, key: Path, servers, fail=False):
        self.port = _free_port()
        self.httpd = ThreadingHTTPServer(('127.0.0.1', self.port), _RegisterHandler)
        self.httpd.requests = []
        self.httpd.servers = list(servers)
        self.httpd.fail = fail
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(str(cert), str(key))
        self.httpd.socket = context.wrap_socket(self.httpd.socket, server_side=True)
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()

    @property
    def url(self):
        return f'https://127.0.0.1:{self.port}'

    def close(self):
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(timeout=2)


class PlayerServerFailoverTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.home = Path(self.temp.name)
        self.install = self.home / '.local/share/screentra-client'
        self.install.mkdir(parents=True)
        self.home_patch = mock.patch.object(Path, 'home', return_value=self.home)
        self.home_patch.start()
        self.env_patch = mock.patch.dict(os.environ, {
            'SCREENTRA_FAILOVER_THRESHOLD': '3',
            'RIPLEY_CA_CERT': '',
        }, clear=False)
        self.env_patch.start()

    def tearDown(self):
        self.env_patch.stop()
        self.home_patch.stop()
        self.temp.cleanup()

    def test_servers_json_is_persisted_atomically_and_keeps_legacy_server_file_in_sync(self):
        current, servers = heartbeat.apply_register_servers(
            {'servers': ['https://primary.example', 'https://standby.example']},
            'https://primary.example',
            self.install,
        )
        self.assertEqual(current, 'https://primary.example')
        self.assertEqual(servers, ['https://primary.example', 'https://standby.example'])
        stored = json.loads((self.install / 'servers.json').read_text(encoding='utf-8'))
        self.assertEqual(stored['servers'], servers)
        self.assertEqual(
            (self.install / 'server').read_text(encoding='utf-8').strip(),
            'https://primary.example',
        )
        leftovers = list(self.install.glob('.servers.json.*.tmp'))
        self.assertEqual(leftovers, [])

    def test_invalid_or_insecure_servers_are_rejected(self):
        heartbeat.persist_servers_list(
            ['https://primary.example', 'https://standby.example'],
            self.install,
        )
        heartbeat.write_current_server('https://primary.example', self.install)
        current, servers = heartbeat.apply_register_servers(
            {'servers': ['https://primary.example', 'http://evil.example']},
            'https://primary.example',
            self.install,
        )
        self.assertEqual(current, 'https://primary.example')
        self.assertEqual(servers, ['https://primary.example', 'https://standby.example'])
        stored = json.loads((self.install / 'servers.json').read_text(encoding='utf-8'))
        self.assertEqual(stored['servers'], ['https://primary.example', 'https://standby.example'])
        self.assertIsNone(heartbeat.validated_servers_list(['https://ok.example', 'not-a-url']))
        self.assertIsNone(heartbeat.validated_servers_list(['ftp://files.example']))

    def test_working_server_is_kept_when_it_remains_in_the_new_list(self):
        heartbeat.write_current_server('https://standby.example', self.install)
        current, servers = heartbeat.apply_register_servers(
            {'servers': ['https://primary.example', 'https://standby.example']},
            'https://standby.example',
            self.install,
        )
        self.assertEqual(current, 'https://standby.example')
        self.assertEqual(servers[0], 'https://primary.example')
        self.assertEqual(
            (self.install / 'server').read_text(encoding='utf-8').strip(),
            'https://standby.example',
        )

    def test_single_server_failures_do_not_rotate_or_write_failed_servers(self):
        heartbeat.write_current_server('https://only.example', self.install)
        state = heartbeat.CheckinFailoverState('https://only.example', self.install)
        for _ in range(5):
            state.on_failure()
        self.assertEqual(state.current_server, 'https://only.example')
        payload = state.attach_failed_servers({'client_id': 'client-1'})
        self.assertNotIn('failed_servers', payload)
        self.assertFalse((self.install / 'servers.json').exists())

    def test_failover_rotates_after_threshold_and_reports_failed_servers_once(self):
        heartbeat.persist_servers_list(
            ['https://primary.example', 'https://standby.example'],
            self.install,
        )
        heartbeat.write_current_server('https://primary.example', self.install)
        state = heartbeat.CheckinFailoverState('https://primary.example', self.install)
        state.on_failure()
        state.on_failure()
        self.assertEqual(state.current_server, 'https://primary.example')
        state.on_failure()
        self.assertEqual(state.current_server, 'https://standby.example')
        self.assertEqual(
            (self.install / 'server').read_text(encoding='utf-8').strip(),
            'https://standby.example',
        )
        payload = state.attach_failed_servers({'client_id': 'client-1'})
        self.assertEqual(payload['failed_servers'], ['https://primary.example'])
        state.on_success({'theme': 'midnight'})
        cleared = state.attach_failed_servers({'client_id': 'client-1'})
        self.assertNotIn('failed_servers', cleared)
        self.assertEqual(state.current_server, 'https://standby.example')

    def test_https_failover_uses_ca_validation_and_sticks_to_the_working_server(self):
        ca_crt, server_crt, server_key = _write_ca_and_server_cert(self.home, 'good')
        os.environ['RIPLEY_CA_CERT'] = str(ca_crt)
        (self.install / 'screentra-cast-signage-ca.crt').write_text(ca_crt.read_text(encoding='utf-8'), encoding='utf-8')

        primary = _HttpsRegisterServer(server_crt, server_key, servers=[], fail=True)
        standby = _HttpsRegisterServer(server_crt, server_key, servers=[], fail=False)
        try:
            servers = [primary.url, standby.url]
            primary.httpd.servers = servers
            standby.httpd.servers = servers
            heartbeat.persist_servers_list(servers, self.install)
            heartbeat.write_current_server(primary.url, self.install)
            state = heartbeat.CheckinFailoverState(primary.url, self.install)

            for _ in range(3):
                data = state.attach_failed_servers({'client_id': 'client-1', 'client_agent': True})
                try:
                    status, _body = heartbeat.post(state.current_server, data)
                except Exception:
                    status = 0
                if status == 200:
                    state.on_success({})
                else:
                    state.on_failure()

            self.assertEqual(state.current_server, standby.url)
            self.assertEqual(
                (self.install / 'server').read_text(encoding='utf-8').strip(),
                standby.url,
            )

            data = state.attach_failed_servers({'client_id': 'client-1', 'client_agent': True})
            self.assertEqual(data['failed_servers'], [primary.url])
            status, body = heartbeat.post(state.current_server, data)
            self.assertEqual(status, 200)
            response = json.loads(body)
            state.on_success(response)
            self.assertEqual(standby.httpd.requests[-1]['failed_servers'], [primary.url])
            self.assertEqual(state.current_server, standby.url)

            follow_up = state.attach_failed_servers({'client_id': 'client-1', 'client_agent': True})
            self.assertNotIn('failed_servers', follow_up)
            status, body = heartbeat.post(state.current_server, follow_up)
            self.assertEqual(status, 200)
            state.on_success(json.loads(body))
            self.assertEqual(state.current_server, standby.url)
            self.assertNotIn('failed_servers', standby.httpd.requests[-1])
        finally:
            primary.close()
            standby.close()

    def test_https_failover_rejects_a_server_signed_by_an_untrusted_ca(self):
        good_ca, good_crt, good_key = _write_ca_and_server_cert(self.home, 'trusted')
        _other_ca, bad_crt, bad_key = _write_ca_and_server_cert(self.home, 'untrusted')
        os.environ['RIPLEY_CA_CERT'] = str(good_ca)
        trusted = _HttpsRegisterServer(good_crt, good_key, servers=[], fail=True)
        untrusted = _HttpsRegisterServer(bad_crt, bad_key, servers=[], fail=False)
        try:
            servers = [trusted.url, untrusted.url]
            heartbeat.persist_servers_list(servers, self.install)
            heartbeat.write_current_server(trusted.url, self.install)
            state = heartbeat.CheckinFailoverState(trusted.url, self.install)
            for _ in range(3):
                try:
                    heartbeat.post(state.current_server, {'client_id': 'client-1'})
                    state.on_success({})
                except Exception:
                    state.on_failure()
            self.assertEqual(state.current_server, untrusted.url)
            with self.assertRaises(Exception):
                heartbeat.post(state.current_server, {'client_id': 'client-1'})
            self.assertEqual(untrusted.httpd.requests, [])
        finally:
            trusted.close()
            untrusted.close()

    def test_renderer_actor_and_admin_ui_reread_the_shared_current_server(self):
        heartbeat.write_current_server('https://primary.example', self.install)
        with mock.patch.dict(os.environ, {'RIPLEY_SERVER_URL': 'https://stale.example'}, clear=False):
            self.assertEqual(renderer._live_player_url(), 'https://primary.example')
            self.assertEqual(actor._shared_current_server_url('https://stale.example'), 'https://primary.example')
            renderer.Handler.cache_dir = self.install / 'cache'
            (self.install / 'cache').mkdir()
            self.assertEqual(renderer._nl_status()['server_url'], 'https://primary.example')

            heartbeat.write_current_server('https://standby.example', self.install)
            self.assertEqual(renderer._live_player_url(), 'https://standby.example')
            self.assertEqual(actor._shared_current_server_url('https://stale.example'), 'https://standby.example')
            self.assertEqual(renderer._nl_status()['server_url'], 'https://standby.example')
            self.assertEqual(renderer._cert_info()['server_url'], 'https://standby.example')


if __name__ == '__main__':
    unittest.main()
