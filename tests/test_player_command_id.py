#!/usr/bin/env python3
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def load_module(name, relative):
    spec = importlib.util.spec_from_file_location(name, ROOT / relative)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


heartbeat = load_module(
    'screentra_player_heartbeat_command_id',
    'player-client/scripts/screentra-player-heartbeat.py',
)
actor = load_module(
    'screentra_player_actor_command_id',
    'player-client/scripts/screentra-player-actor.py',
)


class CommandIdRoundTripTests(unittest.TestCase):
    def test_pending_command_keeps_optional_command_id(self):
        with tempfile.TemporaryDirectory() as cache_dir:
            heartbeat.write_pending_command(
                {
                    'client_id': 'client-a',
                    'action': 'reload_layout',
                    'payload': {},
                    'requested_at': '2026-12-27T00:00:00Z',
                    'command_id': 'cmd-123',
                },
                cache_dir,
            )
            pending = json.loads(Path(cache_dir, 'pending-command.json').read_text())
            self.assertEqual(pending['command_id'], 'cmd-123')

    def test_legacy_pending_command_without_command_id_still_writes(self):
        with tempfile.TemporaryDirectory() as cache_dir:
            heartbeat.write_pending_command(
                {
                    'client_id': 'client-a',
                    'action': 'reload_layout',
                    'payload': {},
                    'requested_at': '2026-12-27T00:00:00Z',
                },
                cache_dir,
            )
            pending = json.loads(Path(cache_dir, 'pending-command.json').read_text())
            self.assertNotIn('command_id', pending)

    def test_result_payload_includes_command_id_when_present(self):
        preserved = heartbeat.preserve_command_id(
            {'action': 'reload_layout', 'ok': True, 'command_id': 'cmd-123'}
        )
        self.assertEqual(preserved['command_id'], 'cmd-123')
        legacy = heartbeat.preserve_command_id({'action': 'reload_layout', 'ok': True})
        self.assertNotIn('command_id', legacy)

    def test_actor_accepts_command_id_and_copies_it_onto_the_result(self):
        valid = {
            'client_id': 'client-a',
            'action': 'refresh_cache',
            'payload': {},
            'requested_at': '2026-12-27T00:00:00Z',
            'command_id': 'cmd-456',
            'expires_at': '2026-12-27T00:10:00Z',
        }
        self.assertEqual(actor.validate_pending_command(valid, 'client-a'), valid)
        with self.assertRaises(ValueError):
            actor.validate_pending_command({**valid, 'command_id': ''}, 'client-a')

        with tempfile.TemporaryDirectory() as cache_dir:
            pending = Path(cache_dir, 'pending-command.json')
            result = Path(cache_dir, 'command-result.json')
            pending.write_text(json.dumps(valid))
            original = actor.execute
            actor.execute = lambda action, payload, ctx: {
                'action': action,
                'ok': True,
                'message': 'ok',
                'started_at': '2026-12-27T00:00:01Z',
            }
            try:
                spec = actor._parse_pending_command(pending.read_text())
                actor.validate_pending_command(spec, 'client-a')
                outcome = actor.execute(spec.get('action'), spec.get('payload'), {'client_id': 'client-a'})
                outcome['finished_at'] = '2026-12-27T00:00:02Z'
                outcome['requested_at'] = spec.get('requested_at')
                if spec.get('command_id'):
                    outcome['command_id'] = spec.get('command_id')
                result.write_text(json.dumps(outcome))
            finally:
                actor.execute = original
            reported = heartbeat.preserve_command_id(json.loads(result.read_text()))
            self.assertEqual(reported['command_id'], 'cmd-456')


if __name__ == '__main__':
    unittest.main()
