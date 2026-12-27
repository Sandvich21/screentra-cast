#!/usr/bin/env python3
import importlib.util
import json
import struct
import tempfile
import unittest
import zlib
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]


def load_module(path: Path, name: str):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


watchdog = load_module(
    ROOT / 'player-client/scripts/screentra-player-watchdog.py',
    'screentra_player_watchdog_test',
)
heartbeat = load_module(
    ROOT / 'player-client/scripts/screentra-player-heartbeat.py',
    'screentra_player_heartbeat_watchdog_test',
)


def _png_chunk(kind: bytes, data: bytes) -> bytes:
    return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data) & 0xFFFFFFFF)


def encode_png_rgb(width: int, height: int, pixels: list[tuple[int, int, int]]) -> bytes:
    raw = bytearray()
    for y in range(height):
        raw.append(0)
        for x in range(width):
            raw.extend(pixels[y * width + x])
    ihdr = struct.pack('>IIBBBBB', width, height, 8, 2, 0, 0, 0)
    return (
        b'\x89PNG\r\n\x1a\n'
        + _png_chunk(b'IHDR', ihdr)
        + _png_chunk(b'IDAT', zlib.compress(bytes(raw), 9))
        + _png_chunk(b'IEND', b'')
    )


def solid_png(width: int, height: int, color: tuple[int, int, int]) -> bytes:
    return encode_png_rgb(width, height, [color] * (width * height))


def varied_png(width: int = 64, height: int = 48) -> bytes:
    pixels = []
    for y in range(height):
        for x in range(width):
            pixels.append(((x * 17) % 256, (y * 29) % 256, ((x + y) * 13) % 256))
    return encode_png_rgb(width, height, pixels)


def shifted_png(width: int = 64, height: int = 48, shift: int = 11) -> bytes:
    pixels = []
    for y in range(height):
        for x in range(width):
            pixels.append((((x + shift) * 17) % 256, ((y + shift) * 29) % 256, ((x + y + shift) * 13) % 256))
    return encode_png_rgb(width, height, pixels)


class WatchdogAnalysisTests(unittest.TestCase):
    def test_blank_detection_flags_solid_frames_and_accepts_varied_images(self):
        for color in ((0, 0, 0), (255, 255, 255), (32, 96, 160)):
            analysis = watchdog.analyze_png(solid_png(40, 30, color))
            self.assertTrue(analysis['blank'], color)
            self.assertLess(analysis['variance'], watchdog.BLANK_VARIANCE_THRESHOLD)
        varied = watchdog.analyze_png(varied_png())
        self.assertFalse(varied['blank'])
        self.assertGreaterEqual(varied['variance'], watchdog.BLANK_VARIANCE_THRESHOLD)

    def test_frozen_dhash_matches_identical_frames_and_diverges_on_change(self):
        first = watchdog.analyze_png(varied_png())
        same = watchdog.analyze_png(varied_png(), previous_hash=first['dhash'])
        changed = watchdog.analyze_png(shifted_png(), previous_hash=first['dhash'])
        self.assertEqual(watchdog.hamming_distance(first['dhash'], same['dhash']), 0)
        self.assertTrue(same['frozen'])
        self.assertFalse(changed['frozen'])
        self.assertGreater(
            watchdog.hamming_distance(first['dhash'], changed['dhash']),
            watchdog.FROZEN_HAMMING_MAX,
        )

    def test_static_default_skips_frozen_checks_until_dynamic_and_not_static(self):
        self.assertFalse(watchdog.display_is_dynamic({}))
        self.assertFalse(watchdog.display_is_dynamic({'dynamic': False}))
        self.assertFalse(watchdog.display_is_dynamic({'dynamic': True, 'watchdog_static': True}))
        self.assertTrue(watchdog.display_is_dynamic({'dynamic': True}))
        self.assertTrue(watchdog.display_is_dynamic({'dynamic': True, 'watchdog_static': False}))


class WatchdogStateTests(unittest.TestCase):
    def test_three_sample_hysteresis_is_required_before_blank_escalation(self):
        state = watchdog.empty_display_state(0)
        now = 1_800_000_000.0
        for index in range(2):
            state = watchdog.apply_sample(
                state, now=now + index, sleeping=False, blank=True, frozen=False,
                check_frozen=False, adopted=True,
            )
            self.assertEqual(state['status'], 'ok')
            self.assertEqual(state['consecutive_bad'], index + 1)
        state = watchdog.apply_sample(
            state, now=now + 2, sleeping=False, blank=True, frozen=False,
            check_frozen=False, adopted=True,
        )
        self.assertEqual(state['status'], 'blank')
        self.assertEqual(state['consecutive_bad'], 3)
        self.assertTrue(state['since'])

    def test_intentional_sleep_skips_blank_and_frozen_alerts(self):
        state = watchdog.empty_display_state(1)
        state = watchdog.apply_sample(
            state, now=1_800_000_000.0, sleeping=True, blank=True, frozen=True,
            check_frozen=True, adopted=True,
        )
        self.assertEqual(state['status'], 'sleeping')
        self.assertEqual(state['consecutive_bad'], 0)
        self.assertFalse(watchdog.should_recover(state, 1_800_000_000.0))

    def test_static_display_keeps_blank_check_and_skips_frozen_check(self):
        state = watchdog.empty_display_state(0)
        now = 1_800_000_100.0
        for index in range(3):
            state = watchdog.apply_sample(
                state, now=now + index, sleeping=False, blank=False, frozen=True,
                check_frozen=False, adopted=True,
            )
        self.assertEqual(state['status'], 'ok')
        self.assertEqual(state['consecutive_bad'], 0)
        for index in range(3):
            state = watchdog.apply_sample(
                state, now=now + 10 + index, sleeping=False, blank=True, frozen=False,
                check_frozen=False, adopted=True,
            )
        self.assertEqual(state['status'], 'blank')

    def test_unadopted_clients_do_not_escalate_or_recover(self):
        state = watchdog.empty_display_state(0)
        for index in range(3):
            state = watchdog.apply_sample(
                state, now=1_800_000_200.0 + index, sleeping=False, blank=True, frozen=True,
                check_frozen=True, adopted=False,
            )
        self.assertEqual(state['status'], 'ok')
        self.assertEqual(state['reason'], 'waiting for adoption')
        self.assertFalse(watchdog.should_recover(state, 1_800_000_203.0))

    def test_tier1_recovery_is_rate_limited_to_two_per_hour(self):
        state = watchdog.empty_display_state(0)
        now = 1_800_000_300.0
        for index in range(3):
            state = watchdog.apply_sample(
                state, now=now + index, sleeping=False, blank=True, frozen=False,
                check_frozen=False, adopted=True,
            )
        self.assertTrue(watchdog.should_recover(state, now + 3))
        state = watchdog.mark_recovery(state, now + 3, True, 'restarted')
        self.assertEqual(state['recoveries_last_hour'], 1)
        for index in range(3):
            state = watchdog.apply_sample(
                state, now=now + 200 + index, sleeping=False, blank=True, frozen=False,
                check_frozen=False, adopted=True,
            )
        self.assertTrue(watchdog.should_recover(state, now + 203))
        state = watchdog.mark_recovery(state, now + 203, True, 'restarted')
        self.assertEqual(state['recoveries_last_hour'], 2)
        for index in range(3):
            state = watchdog.apply_sample(
                state, now=now + 400 + index, sleeping=False, blank=True, frozen=False,
                check_frozen=False, adopted=True,
            )
        self.assertFalse(watchdog.should_recover(state, now + 403))
        self.assertEqual(state['status'], 'blank')


class WatchdogTickAndHeartbeatTests(unittest.TestCase):
    def _write_display(self, cache: Path, index: int = 0, connector: str = 'HDMI-A-1'):
        (cache / f'display-{index}.json').write_text(json.dumps({
            'display_index': index,
            'connector': connector,
            'enabled': True,
            'connected': True,
        }), encoding='utf-8')

    def test_tick_recovers_blank_display_with_restart_renderer(self):
        with tempfile.TemporaryDirectory() as temp:
            cache = Path(temp)
            self._write_display(cache)
            recoveries = []

            def capture(_connector):
                return solid_png(32, 24, (0, 0, 0))

            def recover(display_index):
                recoveries.append(display_index)
                return True, 'renderer restarted'

            now = 1_800_000_500.0
            for step in range(3):
                watchdog.run_watchdog_tick(
                    cache, adopted=True, now=now + step, capture_fn=capture, recover_fn=recover,
                )
            self.assertEqual(recoveries, [0])
            state = watchdog.load_watchdog_state(cache)
            self.assertEqual(state['displays'][0]['status'], 'recovering')
            self.assertEqual(state['displays'][0]['recoveries_last_hour'], 1)

    def test_tick_skips_sleeping_and_unadopted_displays(self):
        with tempfile.TemporaryDirectory() as temp:
            cache = Path(temp)
            self._write_display(cache)
            watchdog.record_display_power_intent(cache, 0, 'off', 'display_power')
            captures = []

            def capture(_connector):
                captures.append(1)
                return solid_png(16, 16, (255, 255, 255))

            watchdog.run_watchdog_tick(
                cache, adopted=True, now=1_800_000_600.0, capture_fn=capture,
                recover_fn=lambda _index: (_ for _ in ()).throw(AssertionError('recovered')),
            )
            self.assertEqual(captures, [])
            self.assertEqual(watchdog.load_watchdog_state(cache)['displays'][0]['status'], 'sleeping')

            watchdog.record_display_power_intent(cache, 0, 'on', 'display_power')
            watchdog.run_watchdog_tick(
                cache, adopted=False, now=1_800_000_601.0, capture_fn=capture,
                recover_fn=lambda _index: (_ for _ in ()).throw(AssertionError('recovered')),
            )
            self.assertEqual(captures, [])
            self.assertEqual(watchdog.load_watchdog_state(cache)['displays'][0]['reason'], 'waiting for adoption')

    def test_heartbeat_payload_includes_optional_watchdog_and_omits_it_when_absent(self):
        with tempfile.TemporaryDirectory() as temp:
            cache = Path(temp)
            args = SimpleNamespace(
                client_id='client-watchdog',
                name='player',
                role='player',
                version='0.1.22',
                cache_dir=str(cache),
                active_layout_id=None,
                max_displays=1,
            )
            with mock.patch.object(heartbeat, 'detect_displays', return_value=[]), \
                    mock.patch.object(heartbeat, 'read_mem', return_value=(1, 2)), \
                    mock.patch.object(heartbeat, 'read_disk', return_value=(1, 2)), \
                    mock.patch.object(heartbeat, 'read_uptime', return_value=10), \
                    mock.patch.object(heartbeat, 'read_cpu_usage', return_value=0.1), \
                    mock.patch.object(heartbeat, 'read_cpu_temp', return_value=None), \
                    mock.patch.object(heartbeat, 'read_command_result', return_value=(None, None)), \
                    mock.patch.object(heartbeat, '_display_governance_count', return_value=None), \
                    mock.patch.object(heartbeat, '_touch_binding', return_value=None), \
                    mock.patch.object(heartbeat, '_read_theme', return_value=None), \
                    mock.patch.object(heartbeat, 'local_ip', return_value='127.0.0.1'):
                legacy = heartbeat.payload(args)
                self.assertNotIn('watchdog', legacy)

                report_state = {
                    'updated_at': watchdog.utc_now_iso(),
                    'displays': [{
                        'display': 0,
                        'status': 'frozen',
                        'since': '2026-12-27T06:00:00Z',
                        'last_recovery_at': None,
                        'recoveries_last_hour': 0,
                        'reason': 'identical consecutive frames',
                    }],
                }
                watchdog.save_watchdog_state(cache, report_state)
                current = heartbeat.payload(args)
                self.assertEqual(current['watchdog']['displays'][0]['health'], 'frozen')
                self.assertEqual(current['watchdog']['displays'][0]['display'], 0)
                encoded = json.loads(json.dumps(current['watchdog']))
                self.assertEqual(encoded['displays'][0]['reason'], 'identical consecutive frames')
                self.assertIn('updated_at', encoded)

    def test_stale_watchdog_state_is_omitted_from_the_register_payload(self):
        with tempfile.TemporaryDirectory() as temp:
            cache = Path(temp)
            watchdog.save_watchdog_state(cache, {
                'updated_at': '2020-01-01T00:00:00Z',
                'displays': [{'display': 0, 'status': 'blank'}],
            })
            self.assertIsNone(watchdog.load_watchdog_report(cache, now=1_800_000_700.0))


if __name__ == '__main__':
    unittest.main()
