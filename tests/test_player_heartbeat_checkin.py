#!/usr/bin/env python3
import importlib.util
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    'screentra_player_heartbeat_checkin',
    ROOT / 'player-client/scripts/screentra-player-heartbeat.py',
)
heartbeat = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(heartbeat)


class FixedRng:
    def __init__(self, unit=0.0):
        self.unit = unit

    def uniform(self, low, high):
        # unit is in [-1, 1] relative to the half-span.
        mid = (low + high) / 2.0
        half = (high - low) / 2.0
        return mid + (self.unit * half)


class HeartbeatCheckinIntervalTests(unittest.TestCase):
    def test_server_next_checkin_seconds_is_used_and_clamped(self):
        self.assertEqual(
            heartbeat.next_heartbeat_sleep_seconds({'next_checkin_seconds': 42}, 30, 0, True),
            42,
        )
        self.assertEqual(
            heartbeat.next_heartbeat_sleep_seconds({'next_checkin_seconds': 1}, 30, 0, True),
            5,
        )
        self.assertEqual(
            heartbeat.next_heartbeat_sleep_seconds({'next_checkin_seconds': 9999}, 30, 0, True),
            3600,
        )
        self.assertEqual(heartbeat.parse_next_checkin_seconds({'next_checkin_seconds': 5}), 5)
        self.assertEqual(heartbeat.parse_next_checkin_seconds({'next_checkin_seconds': 3600}), 3600)
        self.assertEqual(heartbeat.parse_next_checkin_seconds({'next_checkin_seconds': 4.4}), 5)
        self.assertEqual(heartbeat.parse_next_checkin_seconds({'next_checkin_seconds': 3600.6}), 3600)

    def test_missing_or_invalid_server_interval_falls_back_to_local_interval_with_jitter(self):
        rng = FixedRng(0.0)
        self.assertEqual(
            heartbeat.next_heartbeat_sleep_seconds({}, 30, 0, True, rng=rng),
            30,
        )
        self.assertEqual(
            heartbeat.next_heartbeat_sleep_seconds({'next_checkin_seconds': 'nope'}, 30, 0, True, rng=rng),
            30,
        )
        self.assertEqual(
            heartbeat.next_heartbeat_sleep_seconds({'next_checkin_seconds': True}, 30, 0, True, rng=rng),
            30,
        )
        self.assertEqual(
            heartbeat.next_heartbeat_sleep_seconds({'next_checkin_seconds': 0}, 30, 0, True, rng=rng),
            30,
        )
        high = heartbeat.next_heartbeat_sleep_seconds({}, 30, 0, True, rng=FixedRng(1.0))
        low = heartbeat.next_heartbeat_sleep_seconds({}, 30, 0, True, rng=FixedRng(-1.0))
        self.assertEqual(high, 34)  # 30 + 15%
        self.assertEqual(low, 26)   # 30 - 15%
        self.assertIsNone(heartbeat.parse_next_checkin_seconds(None))
        self.assertIsNone(heartbeat.parse_next_checkin_seconds({'theme': 'midnight'}))

    def test_failure_backoff_grows_caps_and_resets_after_success(self):
        rng = FixedRng(0.0)
        first = heartbeat.next_heartbeat_sleep_seconds(None, 30, 1, False, rng=rng)
        second = heartbeat.next_heartbeat_sleep_seconds(None, 30, 2, False, rng=rng)
        third = heartbeat.next_heartbeat_sleep_seconds(None, 30, 3, False, rng=rng)
        self.assertEqual(first, 30)
        self.assertEqual(second, 60)
        self.assertEqual(third, 120)
        capped = heartbeat.next_heartbeat_sleep_seconds(None, 30, 12, False, rng=rng)
        self.assertEqual(capped, 3600)
        recovered = heartbeat.next_heartbeat_sleep_seconds(
            {'next_checkin_seconds': 28},
            30,
            0,
            True,
            rng=rng,
        )
        self.assertEqual(recovered, 28)
        fallback_after_recovery = heartbeat.next_heartbeat_sleep_seconds({}, 30, 0, True, rng=rng)
        self.assertEqual(fallback_after_recovery, 30)

    def test_next_change_at_wakes_sooner_than_checkin_interval(self):
        now = heartbeat.datetime(2026, 12, 27, 12, 0, 0, tzinfo=heartbeat.timezone.utc)
        sleep_for = heartbeat.next_heartbeat_sleep_seconds(
            {'next_checkin_seconds': 30},
            30,
            0,
            True,
            config_payload={'next_change_at': '2026-12-27T12:00:12Z'},
            now=now,
        )
        self.assertEqual(sleep_for, 13)

    def test_next_change_at_uses_floor_when_already_due_or_clock_skewed(self):
        now = heartbeat.datetime(2026, 12, 27, 12, 0, 0, tzinfo=heartbeat.timezone.utc)
        due = heartbeat.next_heartbeat_sleep_seconds(
            {'next_checkin_seconds': 30},
            30,
            0,
            True,
            config_payload={'next_change_at': '2026-12-27T11:59:50Z'},
            now=now,
        )
        self.assertEqual(due, heartbeat.NEXT_CHANGE_WAKE_FLOOR_SECONDS)
        later = heartbeat.next_heartbeat_sleep_seconds(
            {'next_checkin_seconds': 30},
            30,
            0,
            True,
            config_payload={'next_change_at': '2026-12-27T13:00:00Z'},
            now=now,
        )
        self.assertEqual(later, 30)
        ignored = heartbeat.next_heartbeat_sleep_seconds(
            {'next_checkin_seconds': 30},
            30,
            0,
            True,
            config_payload={'next_change_at': 'not-a-time'},
            now=now,
        )
        self.assertEqual(ignored, 30)


if __name__ == '__main__':
    unittest.main()
