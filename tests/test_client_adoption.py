#!/usr/bin/env python3
import importlib.util
import json
import os
import stat
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    'screentra_client_adoption',
    ROOT / 'player-client/scripts/screentra-client-adoption.py',
)
adoption = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(adoption)


class ClientAdoptionTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.install = Path(self.temp.name)
        self.addCleanup(self.temp.cleanup)

    def test_generate_adoption_code_uses_secrets_and_is_six_digits(self):
        with mock.patch.object(adoption.secrets, 'randbelow', return_value=42) as randbelow:
            code = adoption.generate_adoption_code()
        randbelow.assert_called_once_with(1_000_000)
        self.assertEqual(code, '000042')
        source = (ROOT / 'player-client/scripts/screentra-client-adoption.py').read_text(encoding='utf-8')
        self.assertIn('secrets.randbelow', source)
        self.assertNotIn('client_pairing_code', source)
        self.assertNotIn('3912', source)
        self.assertNotIn('import socket', source)
        self.assertNotIn('SOCK_DGRAM', source)
        self.assertNotIn('bind(', source)

    def test_state_file_is_created_with_0600_permissions(self):
        state = adoption.ensure_adoption_code(self.install, now=1_700_000_000)
        path = adoption.adoption_state_path(self.install)
        self.assertTrue(path.is_file())
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        stored = json.loads(path.read_text(encoding='utf-8'))
        self.assertEqual(stored['code'], state['code'])
        self.assertEqual(stored['attempts'], 0)
        self.assertEqual(stored['expires_at'], 1_700_000_000 + adoption.CODE_TTL_SECONDS)
        self.assertRegex(stored['code'], r'^\d{6}$')

    def test_code_rotates_after_fifteen_minutes(self):
        first = adoption.ensure_adoption_code(self.install, now=1_000.0)
        still_valid = adoption.ensure_adoption_code(self.install, now=1_000.0 + 899)
        self.assertEqual(still_valid['code'], first['code'])
        rotated = adoption.ensure_adoption_code(self.install, now=1_000.0 + 900)
        self.assertNotEqual(rotated['code'], first['code'])
        self.assertEqual(rotated['attempts'], 0)
        self.assertEqual(rotated['expires_at'], 1_000.0 + 900 + adoption.CODE_TTL_SECONDS)

    def test_five_failed_attempts_rotate_the_code(self):
        first = adoption.ensure_adoption_code(self.install, now=2_000.0)
        state = first
        for expected_attempts in (1, 2, 3, 4):
            state = adoption.record_failed_attempt(self.install, now=2_010.0)
            self.assertEqual(state['code'], first['code'])
            self.assertEqual(state['attempts'], expected_attempts)
        rotated = adoption.record_failed_attempt(self.install, now=2_020.0)
        self.assertNotEqual(rotated['code'], first['code'])
        self.assertEqual(rotated['attempts'], 0)
        self.assertEqual(rotated['expires_at'], 2_020.0 + adoption.CODE_TTL_SECONDS)

    def test_server_file_clears_leftover_adoption_state_and_stays_idle(self):
        adoption.ensure_adoption_code(self.install, now=3_000.0)
        self.assertTrue(adoption.adoption_state_path(self.install).is_file())
        (self.install / 'server').write_text('https://signage.example:3000\n', encoding='utf-8')
        self.assertTrue(adoption.is_adopted(self.install))
        self.assertIsNone(adoption.ensure_adoption_code(self.install, now=3_010.0))
        self.assertFalse(adoption.adoption_state_path(self.install).exists())
        self.assertEqual(adoption.run_loop(self.install, once=True), 0)
        self.assertFalse(adoption.adoption_state_path(self.install).exists())

    def test_mark_adopted_clears_state_for_later_network_adoption(self):
        adoption.ensure_adoption_code(self.install, now=4_000.0)
        adoption.mark_adopted(self.install)
        self.assertFalse(adoption.adoption_state_path(self.install).exists())


if __name__ == '__main__':
    unittest.main()
