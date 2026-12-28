#!/usr/bin/env python3
import importlib.util
import json
import os
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    'screentra_cast_client_updater',
    ROOT / 'player-client/scripts/screentra-cast-client-updater.py',
)
updater = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(updater)


class PlayerClientUpdaterTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.install = self.root / 'home/board/.local/share/screentra-client'
        self.update = self.root / 'var/lib/screentra-cast/update'
        self.libexec = self.root / 'usr/local/libexec'
        self.bin_dir = self.root / 'home/board/.local/bin'
        self.usr_bin = self.root / 'usr/local/bin'
        self.systemd = self.root / 'etc/systemd/system'
        self.systemd_user = self.root / 'home/board/.config/systemd/user'
        self.digest = self.root / 'etc/screentra-cast/client-update.sha256'
        for path in (
            self.install / 'cache',
            self.update,
            self.libexec,
            self.bin_dir,
            self.usr_bin,
            self.systemd,
            self.systemd_user,
            self.digest.parent,
        ):
            path.mkdir(parents=True, exist_ok=True)
        (self.install / 'VERSION').write_text('0.1.21\n', encoding='ascii')
        (self.install / 'screentra-client-heartbeat.py').write_text('old-heartbeat\n', encoding='utf-8')
        (self.install / 'screentra-client-actor.py').write_text('old-actor\n', encoding='utf-8')
        (self.install / 'client-id').write_text('client-keep\n', encoding='utf-8')
        (self.install / 'client-auth-token').write_text('token-keep\n', encoding='utf-8')
        (self.install / 'server').write_text('https://signage.example\n', encoding='utf-8')
        (self.install / 'servers.json').write_text('["https://signage.example"]\n', encoding='utf-8')
        (self.install / 'screentra-cast-signage-ca.crt').write_text('ca-keep\n', encoding='utf-8')
        (self.libexec / 'screentra-cast-client-updater.py').write_text('old-updater\n', encoding='utf-8')
        (self.systemd_user / 'screentra-client-heartbeat.service').write_text('old-unit\n', encoding='utf-8')
        (self.bin_dir / 'screentra-client-status').write_text('old-status\n', encoding='utf-8')
        (self.usr_bin / 'screentra-kiosk.sh').write_text('old-kiosk\n', encoding='utf-8')
        self.digest.write_text('a' * 64 + '\n', encoding='ascii')
        self.env = {
            'SCREENTRA_UPDATE_ROOT': str(self.root),
            'SCREENTRA_UPDATE_SKIP_SYSTEMD': '1',
            'INSTALL_DIR': str(self.install),
            'UPDATE_DIR': str(self.update),
            'LIBEXEC_DIR': str(self.libexec),
            'BIN_DIR': str(self.bin_dir),
            'USR_BIN_DIR': str(self.usr_bin),
            'SYSTEMD_DIR': str(self.systemd),
            'SYSTEMD_USER_DIR': str(self.systemd_user),
            'DIGEST_FILE': str(self.digest),
            'RESULT_FILE': str(self.update / 'result.json'),
            'REQUEST_FILE': str(self.update / 'request'),
            'VERIFY_SECONDS': '30',
            'SERVER_URL': 'https://signage.example',
            'CLIENT_ID': 'client-keep',
        }
        self._old = {key: os.environ.get(key) for key in self.env}
        os.environ.update(self.env)

    def tearDown(self):
        for key, value in self._old.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value
        self.temp.cleanup()

    def layout(self):
        return updater.Layout()

    def write_installer(self, body: str) -> Path:
        path = self.root / 'installer.sh'
        path.write_text(body, encoding='utf-8')
        path.chmod(0o700)
        return path

    def succeeding_installer(self) -> Path:
        return self.write_installer(
            '#!/bin/bash\n'
            f'printf "0.1.22\\n" > "{self.install}/VERSION"\n'
            f'printf "new-heartbeat\\n" > "{self.install}/screentra-client-heartbeat.py"\n'
            f'printf "new-actor\\n" > "{self.install}/screentra-client-actor.py"\n'
            f'printf "new-updater\\n" > "{self.libexec}/screentra-cast-client-updater.py"\n'
            'exit 0\n'
        )

    def failing_installer(self) -> Path:
        return self.write_installer(
            '#!/bin/bash\n'
            f'printf "0.1.22\\n" > "{self.install}/VERSION"\n'
            f'printf "broken-heartbeat\\n" > "{self.install}/screentra-client-heartbeat.py"\n'
            'exit 1\n'
        )

    def assert_identity_preserved(self):
        self.assertEqual((self.install / 'client-id').read_text(encoding='utf-8'), 'client-keep\n')
        self.assertEqual((self.install / 'client-auth-token').read_text(encoding='utf-8'), 'token-keep\n')
        self.assertEqual((self.install / 'server').read_text(encoding='utf-8'), 'https://signage.example\n')
        self.assertEqual((self.install / 'servers.json').read_text(encoding='utf-8'), '["https://signage.example"]\n')
        self.assertEqual((self.install / 'screentra-cast-signage-ca.crt').read_text(encoding='utf-8'), 'ca-keep\n')

    def test_backup_and_restore_preserve_identity_token_and_ca(self):
        layout = self.layout()
        updater.snapshot_previous(layout)
        previous = self.update / 'previous' / 'install'
        self.assertTrue((previous / 'VERSION').is_file())
        self.assertFalse((previous / 'client-id').exists())
        self.assertFalse((previous / 'client-auth-token').exists())
        self.assertFalse((previous / 'screentra-cast-signage-ca.crt').exists())
        media = self.install / 'media-cache' / 'ab' / ('a' * 64)
        media.parent.mkdir(parents=True, exist_ok=True)
        media.write_bytes(b'cached-media')
        updater.snapshot_previous(layout)
        self.assertFalse((self.update / 'previous' / 'install' / 'media-cache').exists())
        self.assertEqual(media.read_bytes(), b'cached-media')
        (self.install / 'VERSION').write_text('0.1.22\n', encoding='ascii')
        (self.install / 'screentra-client-heartbeat.py').write_text('new-heartbeat\n', encoding='utf-8')
        (self.install / 'client-auth-token').write_text('token-keep\n', encoding='utf-8')
        updater.restore_previous(layout)
        self.assertEqual((self.install / 'VERSION').read_text(encoding='ascii'), '0.1.21\n')
        self.assertEqual((self.install / 'screentra-client-heartbeat.py').read_text(encoding='utf-8'), 'old-heartbeat\n')
        self.assert_identity_preserved()

    def test_installer_failure_rolls_back_and_writes_result_fields(self):
        layout = self.layout()
        os.environ['SCREENTRA_UPDATE_INSTALLER_RUNNER'] = '/bin/bash'
        updater.apply_verified_installer(
            layout, self.failing_installer(), 'b' * 64, '0.1.22', 'cmd-fail'
        )
        result = json.loads((self.update / 'result.json').read_text(encoding='utf-8'))
        self.assertFalse(result['ok'])
        self.assertTrue(result['rolled_back'])
        self.assertEqual(result['from_version'], '0.1.21')
        self.assertEqual(result['attempted_version'], '0.1.22')
        self.assertIn('reason', result)
        self.assertIn('finished_at', result)
        self.assertEqual(result['command_id'], 'cmd-fail')
        self.assertEqual((self.install / 'VERSION').read_text(encoding='ascii'), '0.1.21\n')
        self.assertEqual((self.install / 'screentra-client-heartbeat.py').read_text(encoding='utf-8'), 'old-heartbeat\n')
        self.assert_identity_preserved()

    def test_verification_timeout_triggers_rollback(self):
        layout = self.layout()
        os.environ['SCREENTRA_UPDATE_NOW'] = '1000'
        updater.apply_verified_installer(
            layout, self.succeeding_installer(), 'c' * 64, '0.1.22', 'cmd-timeout'
        )
        self.assertEqual((self.install / 'VERSION').read_text(encoding='ascii'), '0.1.22\n')
        pending = json.loads((self.update / 'pending.json').read_text(encoding='utf-8'))
        self.assertEqual(pending['phase'], 'verify')
        os.environ['SCREENTRA_UPDATE_NOW'] = '2000'
        updater.verify_pending(layout)
        result = json.loads((self.update / 'result.json').read_text(encoding='utf-8'))
        self.assertFalse(result['ok'])
        self.assertTrue(result['rolled_back'])
        self.assertEqual(result['reason'], 'post-update heartbeat verification timed out')
        self.assertEqual((self.install / 'VERSION').read_text(encoding='ascii'), '0.1.21\n')
        self.assert_identity_preserved()

    def test_success_clears_pending_state(self):
        layout = self.layout()
        os.environ['SCREENTRA_UPDATE_NOW'] = '1000'
        updater.apply_verified_installer(
            layout, self.succeeding_installer(), 'd' * 64, '0.1.22', 'cmd-ok'
        )
        marker = self.install / 'cache' / 'update-heartbeat-ok.json'
        marker.write_text(json.dumps({'version': '0.1.22', 'registered_at': 1005}), encoding='utf-8')
        os.environ['SCREENTRA_UPDATE_NOW'] = '1010'
        self.assertEqual(updater.verify_pending(layout), 0)
        self.assertFalse((self.update / 'pending.json').exists())
        result = json.loads((self.update / 'result.json').read_text(encoding='utf-8'))
        self.assertTrue(result['ok'])
        self.assertTrue(result['verified'])
        self.assertFalse(result['rolled_back'])
        self.assertEqual(result['attempted_version'], '0.1.22')
        self.assertEqual((self.install / 'VERSION').read_text(encoding='ascii'), '0.1.22\n')
        self.assert_identity_preserved()

    def test_rollback_loop_guard_does_not_flip_again(self):
        layout = self.layout()
        os.environ['SCREENTRA_UPDATE_NOW'] = '1000'
        updater.apply_verified_installer(
            layout, self.succeeding_installer(), 'e' * 64, '0.1.22', 'cmd-loop'
        )
        os.environ['SCREENTRA_UPDATE_NOW'] = '2000'
        updater.verify_pending(layout)
        self.assertEqual((self.install / 'VERSION').read_text(encoding='ascii'), '0.1.21\n')
        pending = json.loads((self.update / 'pending.json').read_text(encoding='utf-8'))
        self.assertEqual(pending['phase'], 'post-rollback')
        # Pretend a second rollback was requested while the restored version is unhealthy.
        updater.write_json(self.update / 'rollback-guard.json', {'active': True}, 0o600)
        updater.write_json(
            self.update / 'pending.json',
            {
                'phase': 'verify',
                'from_version': '0.1.21',
                'attempted_version': '0.1.22',
                'started_at_epoch': 1000,
                'deadline_epoch': 1030,
            },
            0o600,
        )
        (self.install / 'VERSION').write_text('0.1.22\n', encoding='ascii')
        os.environ['SCREENTRA_UPDATE_NOW'] = '3000'
        updater.rollback(layout, json.loads((self.update / 'pending.json').read_text()), 'still unhealthy')
        result = json.loads((self.update / 'result.json').read_text(encoding='utf-8'))
        self.assertTrue(result['loop_guard'])
        self.assertEqual((self.install / 'VERSION').read_text(encoding='ascii'), '0.1.22\n')
        self.assert_identity_preserved()


if __name__ == '__main__':
    unittest.main()
