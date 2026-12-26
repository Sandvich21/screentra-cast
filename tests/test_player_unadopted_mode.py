#!/usr/bin/env python3
import importlib.util
import json
import os
import socket
import subprocess
import tempfile
import threading
import unittest
import urllib.request
from http.server import ThreadingHTTPServer
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]


def load_module(path: Path, name: str):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


heartbeat = load_module(
    ROOT / 'player-client/scripts/screentra-player-heartbeat.py',
    'screentra_player_heartbeat_unadopted',
)
renderer = load_module(
    ROOT / 'player-client/scripts/screentra-player-renderer.py',
    'screentra_player_renderer_unadopted',
)
builder = load_module(
    ROOT / 'player-client/scripts/build-installer.py',
    'screentra_build_installer_unadopted',
)
adoption = load_module(
    ROOT / 'player-client/scripts/screentra-client-adoption.py',
    'screentra_client_adoption_unadopted',
)


def _free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


class HeartbeatUnadoptedWaitTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.home = Path(self.temp.name)
        self.install = self.home / '.local/share/screentra-client'
        self.install.mkdir(parents=True)
        self.env = mock.patch.dict(
            os.environ,
            {
                'HOME': str(self.home),
                'RIPLEY_SERVER_URL': '',
                'SCREENTRA_SERVER_URL': '',
            },
            clear=False,
        )
        self.env.start()
        self.addCleanup(self.env.stop)
        self.addCleanup(self.temp.cleanup)
        self.home_patch = mock.patch.object(heartbeat.Path, 'home', return_value=self.home)
        self.home_patch.start()
        self.addCleanup(self.home_patch.stop)

    def test_configured_server_url_is_unchanged_when_already_set(self):
        os.environ['RIPLEY_SERVER_URL'] = 'https://already.example:3000'
        self.assertEqual(
            heartbeat.configured_server_url(),
            'https://already.example:3000',
        )
        self.assertEqual(
            heartbeat.wait_for_configured_server(poll_seconds=0.01, sleeper=lambda _s: None),
            'https://already.example:3000',
        )

    def test_wait_loop_wakes_when_server_file_appears(self):
        self.assertIsNone(heartbeat.configured_server_url(install_dir=self.install))
        sleeps = {'count': 0}

        def sleeper(_seconds):
            sleeps['count'] += 1
            if sleeps['count'] == 2:
                (self.install / 'server').write_text('https://adopted.example:3000\n', encoding='utf-8')

        url = heartbeat.wait_for_configured_server(
            install_dir=self.install,
            poll_seconds=0.01,
            sleeper=sleeper,
        )
        self.assertEqual(url, 'https://adopted.example:3000')
        self.assertGreaterEqual(sleeps['count'], 2)

    def test_wait_loop_accepts_servers_json(self):
        sleeps = {'count': 0}

        def sleeper(_seconds):
            sleeps['count'] += 1
            (self.install / 'servers.json').write_text(
                json.dumps({'servers': ['https://listed.example:3000']}),
                encoding='utf-8',
            )

        url = heartbeat.wait_for_configured_server(
            install_dir=self.install,
            poll_seconds=0.01,
            sleeper=sleeper,
        )
        self.assertEqual(url, 'https://listed.example:3000')

    def test_missing_server_no_longer_uses_argparse_error_before_waiting(self):
        source = (ROOT / 'player-client/scripts/screentra-player-heartbeat.py').read_text(encoding='utf-8')
        self.assertIn('wait_for_configured_server', source)
        self.assertIn('waiting for adoption: no server URL configured yet', source)
        main_src = source[source.index('def main():'):]
        self.assertIn('if not args.server:', main_src)
        self.assertIn('args.server = wait_for_configured_server(cli_server=cli_server)', main_src)
        wait_block = main_src[main_src.index('if not args.server:'):main_src.index('parsed_server = validate_server_url(args.server)')]
        self.assertNotIn('ap.error', wait_block)


class RendererUnadoptedScreenTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.home = Path(self.temp.name)
        self.install = self.home / '.local/share/screentra-client'
        self.cache = self.install / 'cache'
        self.cache.mkdir(parents=True)
        (self.install / 'client-id').write_text('ripley-testhost\n', encoding='utf-8')
        self.env = mock.patch.dict(
            os.environ,
            {
                'HOME': str(self.home),
                'RIPLEY_CLIENT_DIR': str(self.install),
                'RIPLEY_DISPLAY_INDEX': '0',
            },
            clear=False,
        )
        self.env.start()
        self.addCleanup(self.env.stop)
        self.addCleanup(self.temp.cleanup)
        self.home_patch = mock.patch.object(renderer.Path, 'home', return_value=self.home)
        self.home_patch.start()
        self.addCleanup(self.home_patch.stop)
        renderer.Handler.cache_dir = self.cache
        self.port = _free_port()
        self.httpd = ThreadingHTTPServer(('127.0.0.1', self.port), renderer.Handler)
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()
        self.addCleanup(self._stop_server)

    def _stop_server(self):
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(timeout=2)

    def _get(self, path):
        with urllib.request.urlopen(f'http://127.0.0.1:{self.port}{path}', timeout=3) as response:
            return response.status, response.read().decode('utf-8')

    def test_unadopted_screen_shows_hostname_client_id_and_code(self):
        adoption.ensure_adoption_code(self.install, now=5_000.0)
        code = adoption.load_adoption_state(self.install)['code']
        hostname = socket.gethostname()
        for path in ('/', '/player.html'):
            status, body = self._get(path)
            self.assertEqual(status, 200)
            self.assertIn('Waiting for adoption', body)
            self.assertIn(hostname, body)
            self.assertIn('ripley-testhost', body)
            self.assertIn(code, body)
            self.assertIn('http-equiv="refresh"', body)

    def test_screen_switches_away_once_server_file_appears(self):
        adoption.ensure_adoption_code(self.install, now=6_000.0)
        _status, waiting = self._get('/')
        self.assertIn('Waiting for adoption', waiting)
        (self.install / 'server').write_text('https://adopted.example:3000\n', encoding='utf-8')
        _status, adopted = self._get('/')
        self.assertNotIn('Waiting for adoption', adopted)
        _status, player = self._get('/player.html')
        self.assertNotIn('Waiting for adoption', player)

    def test_nl_status_returns_pairing_code_when_unadopted_and_adopted(self):
        adoption.ensure_adoption_code(self.install, now=7_000.0)
        code = adoption.load_adoption_state(self.install)['code']
        status = renderer._nl_status()
        self.assertTrue(status['unadopted'])
        self.assertEqual(status['pairing_code'], code)
        _http, payload = self._get('/api/status.json')
        data = json.loads(payload)
        self.assertEqual(data['pairing_code'], code)

        (self.install / 'server').write_text('https://adopted.example:3000\n', encoding='utf-8')
        (self.cache / 'last-heartbeat.json').write_text(
            json.dumps({'pairing_code': '654321', 'connection': 'online'}),
            encoding='utf-8',
        )
        adopted = renderer._nl_status()
        self.assertFalse(adopted['unadopted'])
        self.assertEqual(adopted['pairing_code'], '654321')

        (self.cache / 'last-heartbeat.json').unlink()
        fallback = renderer._nl_status()
        self.assertEqual(fallback['pairing_code'], renderer.client_pairing_code('ripley-testhost'))


class InstallerUnadoptedBuildTests(unittest.TestCase):
    def test_build_installer_embeds_adoption_script(self):
        self.assertIn('PY_ADOPTION', builder.SECTIONS)
        self.assertEqual(
            builder.SECTIONS['PY_ADOPTION'],
            ROOT / 'player-client/scripts/screentra-client-adoption.py',
        )
        rendered = builder.render_installer()
        source = (ROOT / 'player-client/scripts/screentra-client-adoption.py').read_text(encoding='utf-8')
        self.assertIn("cat > \"$ADOPTION\" <<'PY_ADOPTION'", rendered)
        self.assertIn(source.strip().splitlines()[1], rendered)
        self.assertIn('def generate_adoption_code()', rendered)
        self.assertIn('screentra-client-adoption.service', rendered)
        self.assertIn('SCREENTRA_CLIENT_ANNOUNCE_V1', source)
        self.assertIn('3912', rendered)
        self.assertIn('RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6', rendered)

    def test_no_server_unadopted_mode_does_not_error_out(self):
        installer = (ROOT / 'player-client/install/player-client.sh').read_text(encoding='utf-8')
        self.assertNotIn('SCREENTRA_SERVER_URL is required', installer)
        self.assertIn('--unadopted', installer)
        self.assertIn('SCREENTRA_UNADOPTED', installer)
        self.assertIn('installing in unadopted mode', installer)
        start = installer.index('if [ "$UNADOPTED_INSTALL" != "1" ] && [ -z "$SERVER_URL" ] && [ -f "$INSTALL_DIR/server" ]; then')
        end = installer.index('\nrun_privileged()', start)
        block = installer[start:end]
        with tempfile.TemporaryDirectory() as temp:
            script = f'''
set -euo pipefail
UNADOPTED_INSTALL=0
SERVER_URL=""
INSTALL_DIR="{temp}"
discover_server() {{ return 1; }}
{block}
printf 'UNADOPTED=%s\\n' "$UNADOPTED_INSTALL"
printf 'SERVER=%s\\n' "$SERVER_URL"
'''
            completed = subprocess.run(
                ['bash', '-c', script],
                check=False,
                capture_output=True,
                text=True,
            )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn('UNADOPTED=1', completed.stdout)
        self.assertIn('installing in unadopted mode', completed.stdout)

    def test_existing_https_server_url_still_validates(self):
        installer = (ROOT / 'player-client/install/player-client.sh').read_text(encoding='utf-8')
        start = installer.index('if [ "$UNADOPTED_INSTALL" != "1" ] && [ -z "$SERVER_URL" ] && [ -f "$INSTALL_DIR/server" ]; then')
        end = installer.index('\nrun_privileged()', start)
        block = installer[start:end]
        with tempfile.TemporaryDirectory() as temp:
            script = f'''
set -euo pipefail
UNADOPTED_INSTALL=0
SERVER_URL="https://signage.example:3000"
INSTALL_DIR="{temp}"
discover_server() {{ return 1; }}
{block}
printf 'UNADOPTED=%s\\n' "$UNADOPTED_INSTALL"
printf 'SERVER=%s\\n' "$SERVER_URL"
'''
            completed = subprocess.run(
                ['bash', '-c', script],
                check=True,
                capture_output=True,
                text=True,
            )
        self.assertIn('UNADOPTED=0', completed.stdout)
        self.assertIn('SERVER=https://signage.example:3000', completed.stdout)

    def test_rendered_installer_passes_bash_syntax_check(self):
        rendered = builder.render_installer()
        with tempfile.NamedTemporaryFile('w', suffix='.sh', delete=False) as handle:
            handle.write(rendered)
            path = handle.name
        self.addCleanup(lambda: os.unlink(path) if os.path.exists(path) else None)
        completed = subprocess.run(['bash', '-n', path], capture_output=True, text=True)
        self.assertEqual(completed.returncode, 0, completed.stderr)


if __name__ == '__main__':
    unittest.main()
