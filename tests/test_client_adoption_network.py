#!/usr/bin/env python3
import hashlib
import importlib.util
import json
import os
import socket
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    'screentra_client_adoption_network',
    ROOT / 'player-client/scripts/screentra-client-adoption.py',
)
adoption = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(adoption)

ANNOUNCE_FIELDS = {
    'protocol',
    'client_id',
    'hostname',
    'adoption_port',
    'client_version',
    'pubkey_fingerprint',
    'nonce',
}


def _free_port(sock_type=socket.SOCK_STREAM):
    with socket.socket(socket.AF_INET, sock_type) as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


def _make_ca_pem():
    with tempfile.TemporaryDirectory() as temp:
        cert = Path(temp) / 'ca.crt'
        key = Path(temp) / 'ca.key'
        subprocess.run(
            [
                'openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-keyout', str(key),
                '-out', str(cert), '-days', '1', '-nodes', '-subj', '/CN=Screentra Test CA',
            ],
            check=True,
            capture_output=True,
        )
        return cert.read_text(encoding='utf-8')


class _Adopter:
    """Python test driver that plays the server/adopter role."""

    def __init__(self, host, port, code, timeout=8.0):
        self.host = host
        self.port = port
        self.code = code
        self.timeout = timeout
        self.conn = None
        self.channel = None
        self.client_id = None

    def connect(self):
        self.conn = socket.create_connection((self.host, self.port), timeout=self.timeout)
        self.conn.settimeout(self.timeout)
        return self.conn

    def close(self):
        if self.conn is not None:
            try:
                self.conn.close()
            except OSError:
                pass
            self.conn = None

    def run(self, payload):
        self.connect()
        nonce_a = os.urandom(adoption.NONCE_BYTES)
        # Party A needs B's identity (client_id) before finishing SPAKE2, but the
        # share itself does not. Send a provisional hello after constructing the
        # party with a dummy B identity, then rebuild AAD once B replies.
        # The protocol binds AAD to client_id, so A must learn client_id from B's
        # hello before computing confirmation. SPAKE2 shares themselves do not
        # include AAD; AAD is only used for confirmation keys.
        hello_party = adoption.Spake2Party(
            'A', self.code, adoption.SPAKE_A_IDENTITY, b'pending', b'pending'
        )
        adoption.send_json(self.conn, {
            'type': 'hello',
            'protocol': adoption.ADOPTION_PROTOCOL,
            'nonce': nonce_a.hex(),
            'spake_share': hello_party.share.hex(),
        })
        reply = adoption.recv_json(self.conn)
        if reply.get('type') == 'error':
            return reply
        if reply.get('type') != 'hello' or reply.get('protocol') != adoption.ADOPTION_PROTOCOL:
            raise AssertionError(f'unexpected hello reply: {reply}')
        nonce_b = bytes.fromhex(reply['nonce'])
        client_id = reply['client_id']
        fingerprint = reply['pubkey_fingerprint']
        public = bytes.fromhex(reply['pubkey'])
        if hashlib.sha256(public).hexdigest() != fingerprint:
            raise AssertionError('player pubkey fingerprint mismatch')
        self.client_id = client_id
        aad = adoption.adoption_aad(nonce_a, nonce_b, client_id, fingerprint)
        party = adoption.Spake2Party(
            'A', self.code, adoption.SPAKE_A_IDENTITY, client_id.encode('utf-8'), aad
        )
        # Recreate party A with the same scalar/share so confirmation keys match
        # the share already sent. The share depends only on the code, not AAD.
        party.scalar = hello_party.scalar
        party.share = hello_party.share
        party.w = hello_party.w
        party.finish(bytes.fromhex(reply['spake_share']))
        adoption.send_json(self.conn, {
            'type': 'confirm',
            'protocol': adoption.ADOPTION_PROTOCOL,
            'mac': party.confirmation_mac().hex(),
        })
        confirm = adoption.recv_json(self.conn)
        if confirm.get('type') == 'error':
            return confirm
        if confirm.get('type') != 'confirm':
            raise AssertionError(f'unexpected confirm reply: {confirm}')
        if not party.verify_peer_confirmation(bytes.fromhex(confirm['mac'])):
            raise AssertionError('player confirmation MAC failed')
        key_ab, key_ba = party.session_keys()
        self.channel = adoption.AeadChannel(
            self.conn, key_ab, key_ba, adoption.DIR_ADOPTER_TO_PLAYER, adoption.DIR_PLAYER_TO_ADOPTER
        )
        self.channel.send_json(payload)
        return self.channel.recv_json()


class ClientAdoptionNetworkTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.ca_pem = _make_ca_pem()
        cls.ca_sha256 = hashlib.sha256(cls.ca_pem.encode('utf-8')).hexdigest()

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.install = Path(self.temp.name)
        (self.install / 'client-id').write_text('ripley-adoption-test\n', encoding='utf-8')
        (self.install / 'client-auth-token').write_text('super-secret-client-token-value\n', encoding='utf-8')
        self.announce_port = _free_port(socket.SOCK_DGRAM)
        self.adoption_port = _free_port(socket.SOCK_STREAM)
        self.env = mock.patch.dict(
            os.environ,
            {
                'RIPLEY_CLIENT_DIR': str(self.install),
                'RIPLEY_CLIENT_ID': 'ripley-adoption-test',
                'RIPLEY_CLIENT_VERSION': '0.1.22-test',
                'SCREENTRA_DISCOVERY_PORT': str(self.announce_port),
                'SCREENTRA_ADOPTION_PORT': str(self.adoption_port),
                'SCREENTRA_ADOPTION_BIND': '127.0.0.1',
                'SCREENTRA_ANNOUNCE_TARGET': '127.0.0.1',
                'SCREENTRA_ANNOUNCE_INTERVAL': '0.2',
            },
            clear=False,
        )
        self.env.start()
        self.addCleanup(self.env.stop)
        self.addCleanup(self.temp.cleanup)
        adoption.ensure_adoption_code(self.install)
        self.service = None
        self.thread = None

    def tearDown(self):
        self._stop_service()

    def _start_service(self):
        self.service = adoption.AdoptionService(self.install)
        self.thread = threading.Thread(target=self.service.run, daemon=True)
        self.thread.start()
        deadline = time.time() + 3
        while time.time() < deadline:
            if self.service.bound_port:
                return
            time.sleep(0.02)
        self.fail('adoption listener did not bind')

    def _stop_service(self):
        if self.service is not None:
            self.service.stop()
        if self.thread is not None:
            self.thread.join(timeout=2)
        self.service = None
        self.thread = None

    def _recv_announce(self, timeout=2.0):
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.bind(('127.0.0.1', self.announce_port))
        sock.settimeout(timeout)
        try:
            data, _addr = sock.recvfrom(4096)
        finally:
            sock.close()
        return json.loads(data.decode('utf-8'))

    def _adopt_with_retry(self, code, payload=None):
        payload = self._payload() if payload is None else payload
        deadline = time.time() + 3
        last = None
        while time.time() < deadline:
            adopter = _Adopter('127.0.0.1', self.adoption_port, code)
            try:
                last = adopter.run(payload)
            finally:
                adopter.close()
            if not (isinstance(last, dict) and last.get('code') == 'busy'):
                return last
            time.sleep(0.05)
        return last

    def _payload(self, **overrides):
        payload = {
            'server_url': 'https://signage.example:3000',
            'ca_pem': self.ca_pem,
            'ca_sha256': self.ca_sha256,
        }
        payload.update(overrides)
        return payload

    def test_udp_announcement_schema_does_not_leak_code_or_token(self):
        payload = adoption.build_announce_payload(self.install, nonce='ab' * 16)
        self.assertEqual(set(payload), ANNOUNCE_FIELDS)
        self.assertEqual(payload['protocol'], 'SCREENTRA_CLIENT_ANNOUNCE_V1')
        self.assertEqual(payload['client_id'], 'ripley-adoption-test')
        self.assertEqual(payload['adoption_port'], self.adoption_port)
        self.assertEqual(payload['client_version'], '0.1.22-test')
        self.assertRegex(payload['pubkey_fingerprint'], r'^[0-9a-f]{64}$')
        self.assertEqual(payload['nonce'], 'ab' * 16)
        encoded = json.dumps(payload)
        code = adoption.load_adoption_state(self.install)['code']
        token = (self.install / 'client-auth-token').read_text(encoding='utf-8').strip()
        self.assertNotIn(code, encoded)
        self.assertNotIn(token, encoded)
        self.assertNotIn('code', payload)
        self.assertNotIn('client_auth_token', payload)
        self.assertNotIn('pairing_code', payload)

        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.bind(('127.0.0.1', self.announce_port))
        sock.settimeout(2.0)
        self.addCleanup(sock.close)
        self._start_service()
        data, _addr = sock.recvfrom(4096)
        announced = json.loads(data.decode('utf-8'))
        self.assertEqual(set(announced), ANNOUNCE_FIELDS)
        encoded = json.dumps(announced)
        self.assertNotIn(code, encoded)
        self.assertNotIn(token, encoded)

    def test_happy_path_writes_ca_server_and_optional_servers_then_closes(self):
        self._start_service()
        code = adoption.load_adoption_state(self.install)['code']
        adopter = _Adopter('127.0.0.1', self.adoption_port, code)
        self.addCleanup(adopter.close)
        result = adopter.run(self._payload(
            servers=['https://signage.example:3000', 'https://backup.example:3000'],
            site='HQ',
            building='A',
        ))
        self.assertEqual(result, {'ok': True, 'client_id': 'ripley-adoption-test'})
        self.assertNotIn('client_auth_token', result)
        self.assertNotIn('token', json.dumps(result))
        self.assertEqual(
            (self.install / 'server').read_text(encoding='utf-8').strip(),
            'https://signage.example:3000',
        )
        self.assertEqual(
            (self.install / 'screentra-cast-signage-ca.crt').read_text(encoding='utf-8'),
            self.ca_pem,
        )
        stored = json.loads((self.install / 'servers.json').read_text(encoding='utf-8'))
        self.assertEqual(
            stored['servers'],
            ['https://signage.example:3000', 'https://backup.example:3000'],
        )
        self.assertEqual(list(self.install.glob('.servers.json.*.tmp')), [])
        self.assertEqual((self.install / 'site').read_text(encoding='utf-8').strip(), 'HQ')
        self.assertEqual((self.install / 'building').read_text(encoding='utf-8').strip(), 'A')
        self.assertFalse((self.install / 'adoption-state.json').exists())
        self.assertTrue(adoption.is_adopted(self.install))
        deadline = time.time() + 2
        while time.time() < deadline and self.service.bound_port:
            time.sleep(0.05)
        self.assertIsNone(self.service.bound_port)
        refused = False
        deadline = time.time() + 2
        while time.time() < deadline:
            try:
                probe = socket.create_connection(('127.0.0.1', self.adoption_port), timeout=0.2)
            except OSError:
                refused = True
                break
            else:
                probe.close()
                time.sleep(0.05)
        self.assertTrue(refused, 'adoption listener stayed open after successful adoption')
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.bind(('127.0.0.1', self.announce_port))
        sock.settimeout(0.6)
        with self.assertRaises(socket.timeout):
            sock.recvfrom(4096)
        sock.close()

    def test_omitted_servers_still_writes_servers_json_and_ignores_unknown_fields(self):
        self._start_service()
        code = adoption.load_adoption_state(self.install)['code']
        adopter = _Adopter('127.0.0.1', self.adoption_port, code)
        self.addCleanup(adopter.close)
        result = adopter.run(self._payload(extra_future_field='ignored', site='  HQ  '))
        self.assertEqual(result, {'ok': True, 'client_id': 'ripley-adoption-test'})
        stored = json.loads((self.install / 'servers.json').read_text(encoding='utf-8'))
        self.assertEqual(stored, {'servers': ['https://signage.example:3000']})
        self.assertEqual(
            (self.install / 'server').read_text(encoding='utf-8').strip(),
            'https://signage.example:3000',
        )
        self.assertEqual((self.install / 'site').read_text(encoding='utf-8').strip(), 'HQ')
        self.assertFalse((self.install / 'building').exists())
        self.assertEqual(list(self.install.glob('.servers.json.*.tmp')), [])

    def test_wrong_code_fails_confirmation_and_rotates_on_fifth_failure(self):
        self._start_service()
        first = adoption.load_adoption_state(self.install)
        for expected_attempts in (1, 2, 3, 4):
            result = self._adopt_with_retry('000000')
            self.assertEqual(result.get('type'), 'error')
            self.assertEqual(result.get('code'), 'confirm_failed')
            self.assertFalse((self.install / 'server').exists())
            self.assertFalse((self.install / 'screentra-cast-signage-ca.crt').exists())
            state = adoption.load_adoption_state(self.install)
            self.assertEqual(state['code'], first['code'])
            self.assertEqual(state['attempts'], expected_attempts)
        result = self._adopt_with_retry('000000')
        self.assertEqual(result.get('code'), 'confirm_failed')
        rotated = adoption.load_adoption_state(self.install)
        self.assertNotEqual(rotated['code'], first['code'])
        self.assertEqual(rotated['attempts'], 0)
        self.assertFalse((self.install / 'server').exists())

    def test_ca_mismatch_or_insecure_url_is_rejected_without_writing_files(self):
        self._start_service()
        code = adoption.load_adoption_state(self.install)['code']
        adopter = _Adopter('127.0.0.1', self.adoption_port, code)
        try:
            result = adopter.run(self._payload(ca_sha256='0' * 64))
        finally:
            adopter.close()
        self.assertEqual(result, {'ok': False, 'error': 'ca_mismatch'})
        self.assertFalse((self.install / 'server').exists())
        self.assertFalse((self.install / 'screentra-cast-signage-ca.crt').exists())
        self.assertTrue((self.install / 'adoption-state.json').exists())

        code = adoption.load_adoption_state(self.install)['code']
        adopter = _Adopter('127.0.0.1', self.adoption_port, code)
        try:
            result = adopter.run(self._payload(server_url='http://signage.example:3000'))
        finally:
            adopter.close()
        self.assertEqual(result, {'ok': False, 'error': 'invalid_url'})
        self.assertFalse((self.install / 'server').exists())
        self.assertFalse((self.install / 'screentra-cast-signage-ca.crt').exists())

    def test_concurrent_connection_is_rejected_while_session_is_active(self):
        self._start_service()
        holder = socket.create_connection(('127.0.0.1', self.adoption_port), timeout=2)
        self.addCleanup(holder.close)
        holder.settimeout(2)
        # Keep the first session open without finishing the handshake.
        time.sleep(0.1)
        second = socket.create_connection(('127.0.0.1', self.adoption_port), timeout=2)
        self.addCleanup(second.close)
        second.settimeout(2)
        reply = adoption.recv_json(second)
        self.assertEqual(reply.get('type'), 'error')
        self.assertEqual(reply.get('code'), 'busy')
        self.assertFalse((self.install / 'server').exists())


if __name__ == '__main__':
    unittest.main()
