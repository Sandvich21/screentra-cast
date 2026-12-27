#!/usr/bin/env python3
"""Blank- and frozen-screen watchdog for Screentra Cast player displays.

Captures each enabled physical display at a low rate, analyses a downscaled
grayscale sample, and records per-display health for the heartbeat register
payload. Analysis uses only the Python standard library so the same code
runs in unit tests and on the player image.
"""
from __future__ import annotations

import datetime
import fcntl
import json
import os
import shutil
import stat
import struct
import subprocess
import tempfile
import time
import zlib
from contextlib import contextmanager
from pathlib import Path

WATCHDOG_INTERVAL_SECONDS = 60
WATCHDOG_HYSTERESIS_SAMPLES = 3
WATCHDOG_MAX_RECOVERIES_PER_HOUR = 2
WATCHDOG_STATE_MAX_AGE_SECONDS = 300
WATCHDOG_PREVIEW_FRAME_MAX_AGE_SECONDS = 15
MAX_WATCHDOG_FRAME_BYTES = 16 * 1024 * 1024
MAX_WATCHDOG_STATE_BYTES = 64 * 1024
MAX_PNG_DIMENSION = 7680
BLANK_GRID_SIZE = 32
BLANK_VARIANCE_THRESHOLD = 16.0
FROZEN_HAMMING_MAX = 4
DHASH_WIDTH = 9
DHASH_HEIGHT = 8

HEALTH_OK = 'ok'
HEALTH_BLANK = 'blank'
HEALTH_FROZEN = 'frozen'
HEALTH_SLEEPING = 'sleeping'
HEALTH_RECOVERING = 'recovering'

_PNG_SIGNATURE = b'\x89PNG\r\n\x1a\n'


def utc_now_iso(now: float | None = None) -> str:
    stamp = datetime.datetime.fromtimestamp(
        time.time() if now is None else now, datetime.timezone.utc
    )
    return stamp.replace(microsecond=0).isoformat().replace('+00:00', 'Z')


def watchdog_state_path(cache_dir: Path) -> Path:
    return Path(cache_dir) / 'watchdog-state.json'


def display_power_intent_path(cache_dir: Path, display_index: int) -> Path:
    return Path(cache_dir) / f'display-power-{int(display_index)}.json'


def preview_frame_path(cache_dir: Path, display_index: int) -> Path:
    return Path(cache_dir) / f'display-preview-frame-{int(display_index)}.png'


def capture_lock_path(cache_dir: Path, display_index: int) -> Path:
    return Path(cache_dir) / f'display-capture-{int(display_index)}.lock'


def tick_lock_path(cache_dir: Path) -> Path:
    return Path(cache_dir) / 'watchdog-tick.lock'


def _ensure_real_directory(path: Path, create: bool = False) -> bool:
    current = Path(os.path.abspath(os.fspath(path)).split(os.sep)[0] + os.sep)
    absolute = Path(os.path.abspath(os.fspath(path)))
    for part in absolute.parts[1:]:
        current /= part
        try:
            metadata = os.lstat(current)
        except FileNotFoundError:
            if not create:
                return False
            current.mkdir()
            metadata = os.lstat(current)
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
            raise ValueError('client cache directory is not a real directory')
    return True


def _atomic_write_bytes(path: Path, data: bytes, mode: int = 0o600) -> None:
    _ensure_real_directory(path.parent, create=True)
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=f'.{path.name}.', suffix='.tmp', dir=str(path.parent)
    )
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, 'wb') as handle:
            handle.write(data)
        os.chmod(temporary, mode)
        os.replace(temporary, path)
        temporary = None
    finally:
        if temporary is not None:
            try:
                temporary.unlink()
            except FileNotFoundError:
                pass


def _atomic_write_text(path: Path, text: str, mode: int = 0o600) -> None:
    _atomic_write_bytes(path, text.encode('utf-8'), mode=mode)


def _read_bounded_bytes(path: Path, maximum: int) -> bytes:
    absolute = Path(os.path.abspath(os.fspath(path)))
    current = Path(absolute.anchor)
    for part in absolute.parts[1:]:
        current /= part
        metadata = os.lstat(current)
        if stat.S_ISLNK(metadata.st_mode):
            raise ValueError('file path contains a symlink')
    descriptor = os.open(absolute, os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0))
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > maximum:
            raise ValueError('file is not a bounded regular file')
        raw = os.read(descriptor, maximum + 1)
    finally:
        os.close(descriptor)
    if len(raw) > maximum:
        raise ValueError('file exceeds its bound')
    return raw


def _read_json_file(path: Path, default, maximum: int = MAX_WATCHDOG_STATE_BYTES):
    try:
        return json.loads(_read_bounded_bytes(path, maximum).decode('utf-8'))
    except Exception:
        return default


@contextmanager
def exclusive_lock(path: Path, timeout: float = 2.0):
    """Take an exclusive flock, waiting up to timeout seconds."""
    _ensure_real_directory(path.parent, create=True)
    descriptor = os.open(path, os.O_RDWR | os.O_CREAT | getattr(os, 'O_NOFOLLOW', 0), 0o600)
    deadline = time.monotonic() + max(0.0, timeout)
    locked = False
    try:
        while True:
            try:
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
                locked = True
                break
            except BlockingIOError:
                if time.monotonic() >= deadline:
                    raise TimeoutError(f'lock busy: {path.name}')
                time.sleep(0.05)
        yield
    finally:
        if locked:
            try:
                fcntl.flock(descriptor, fcntl.LOCK_UN)
            except OSError:
                pass
        os.close(descriptor)


def capture_lock(cache_dir: Path, display_index: int, timeout: float = 2.0):
    return exclusive_lock(capture_lock_path(cache_dir, display_index), timeout=timeout)


def record_display_power_intent(cache_dir: Path, display_index: int, state: str, source: str) -> None:
    if state not in {'on', 'off', 'sleep'}:
        return
    payload = {
        'display': int(display_index),
        'state': state,
        'source': source,
        'updated_at': utc_now_iso(),
    }
    _atomic_write_text(display_power_intent_path(cache_dir, display_index), json.dumps(payload, indent=2))


def write_preview_frame(cache_dir: Path, display_index: int, frame: bytes) -> None:
    if not isinstance(frame, (bytes, bytearray)) or not frame or len(frame) > MAX_WATCHDOG_FRAME_BYTES:
        raise ValueError('preview frame is not bounded')
    _atomic_write_bytes(preview_frame_path(cache_dir, display_index), bytes(frame), mode=0o600)
    stamp_path = preview_frame_path(cache_dir, display_index).with_suffix('.json')
    _atomic_write_text(stamp_path, json.dumps({'captured_at': time.time(), 'bytes': len(frame)}))


def read_fresh_preview_frame(cache_dir: Path, display_index: int, now: float | None = None) -> bytes | None:
    now = time.time() if now is None else now
    frame_path = preview_frame_path(cache_dir, display_index)
    stamp = _read_json_file(frame_path.with_suffix('.json'), {})
    captured_at = stamp.get('captured_at') if isinstance(stamp, dict) else None
    try:
        captured_at = float(captured_at)
    except (TypeError, ValueError):
        return None
    if now - captured_at > WATCHDOG_PREVIEW_FRAME_MAX_AGE_SECONDS:
        return None
    try:
        frame = _read_bounded_bytes(frame_path, MAX_WATCHDOG_FRAME_BYTES)
    except Exception:
        return None
    return frame or None


def _paeth(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa = abs(p - a)
    pb = abs(p - b)
    pc = abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def decode_png_luma(data: bytes) -> tuple[int, int, list[int]]:
    """Decode an 8-bit PNG into a flat row-major luma plane (0-255)."""
    if not isinstance(data, (bytes, bytearray)) or data[:8] != _PNG_SIGNATURE:
        raise ValueError('capture is not a PNG')
    offset = 8
    width = height = bit_depth = color = interlace = None
    idat = bytearray()
    while offset + 12 <= len(data):
        length = struct.unpack('>I', data[offset:offset + 4])[0]
        kind = data[offset + 4:offset + 8]
        start = offset + 8
        end = start + length
        if end + 4 > len(data):
            raise ValueError('PNG chunk exceeds the capture bound')
        chunk = data[start:end]
        if kind == b'IHDR':
            if length < 13:
                raise ValueError('PNG IHDR is truncated')
            width, height, bit_depth, color, _comp, _filter, interlace = struct.unpack('>IIBBBBB', chunk[:13])
        elif kind == b'IDAT':
            idat.extend(chunk)
            if len(idat) > MAX_WATCHDOG_FRAME_BYTES:
                raise ValueError('PNG image data exceeds the capture bound')
        elif kind == b'IEND':
            break
        offset = end + 4
    if width is None or height is None:
        raise ValueError('PNG is missing IHDR')
    if bit_depth != 8 or interlace not in (0, None):
        raise ValueError('PNG must be 8-bit non-interlaced')
    if color not in (0, 2, 4, 6):
        raise ValueError('PNG color type is unsupported')
    if width < 1 or height < 1 or width > MAX_PNG_DIMENSION or height > MAX_PNG_DIMENSION:
        raise ValueError('PNG dimensions are outside the supported range')
    channels = {0: 1, 2: 3, 4: 2, 6: 4}[color]
    stride = width * channels
    raw = zlib.decompress(bytes(idat))
    expected = height * (stride + 1)
    if len(raw) < expected:
        raise ValueError('PNG image data is truncated')
    luma = [0] * (width * height)
    prev = bytearray(stride)
    cursor = 0
    for y in range(height):
        filter_type = raw[cursor]
        cursor += 1
        row = bytearray(raw[cursor:cursor + stride])
        cursor += stride
        if filter_type == 1:
            for i in range(stride):
                left = row[i - channels] if i >= channels else 0
                row[i] = (row[i] + left) & 255
        elif filter_type == 2:
            for i in range(stride):
                row[i] = (row[i] + prev[i]) & 255
        elif filter_type == 3:
            for i in range(stride):
                left = row[i - channels] if i >= channels else 0
                row[i] = (row[i] + ((left + prev[i]) // 2)) & 255
        elif filter_type == 4:
            for i in range(stride):
                left = row[i - channels] if i >= channels else 0
                up = prev[i]
                up_left = prev[i - channels] if i >= channels else 0
                row[i] = (row[i] + _paeth(left, up, up_left)) & 255
        elif filter_type != 0:
            raise ValueError('PNG filter type is unsupported')
        base = y * width
        if color == 0:
            luma[base:base + width] = row
        elif color == 4:
            for x in range(width):
                luma[base + x] = row[x * 2]
        elif color == 2:
            for x in range(width):
                r, g, b = row[x * 3:x * 3 + 3]
                luma[base + x] = (r * 299 + g * 587 + b * 114) // 1000
        else:
            for x in range(width):
                r, g, b = row[x * 4:x * 4 + 3]
                luma[base + x] = (r * 299 + g * 587 + b * 114) // 1000
        prev = row
    return width, height, luma


def downscale_luma(width: int, height: int, luma: list[int], out_w: int, out_h: int) -> list[int]:
    if out_w < 1 or out_h < 1:
        raise ValueError('downscale grid is invalid')
    grid = [0] * (out_w * out_h)
    for gy in range(out_h):
        src_y = min(height - 1, (gy * height) // out_h)
        row = src_y * width
        dest = gy * out_w
        for gx in range(out_w):
            src_x = min(width - 1, (gx * width) // out_w)
            grid[dest + gx] = luma[row + src_x]
    return grid


def luma_variance(values: list[int]) -> float:
    if not values:
        return 0.0
    count = len(values)
    mean = sum(values) / count
    return sum((value - mean) ** 2 for value in values) / count


def is_blank_frame(width: int, height: int, luma: list[int]) -> tuple[bool, float]:
    grid = downscale_luma(width, height, luma, BLANK_GRID_SIZE, BLANK_GRID_SIZE)
    variance = luma_variance(grid)
    return variance < BLANK_VARIANCE_THRESHOLD, variance


def dhash64(width: int, height: int, luma: list[int]) -> int:
    grid = downscale_luma(width, height, luma, DHASH_WIDTH, DHASH_HEIGHT)
    bits = 0
    for y in range(DHASH_HEIGHT):
        row = y * DHASH_WIDTH
        for x in range(DHASH_WIDTH - 1):
            bits = (bits << 1) | (1 if grid[row + x] > grid[row + x + 1] else 0)
    return bits


def hamming_distance(left: int, right: int) -> int:
    return (int(left) ^ int(right)).bit_count()


def is_frozen_hash(previous: int | None, current: int) -> bool:
    if previous is None:
        return False
    return hamming_distance(previous, current) <= FROZEN_HAMMING_MAX


def analyze_png(frame: bytes, previous_hash: int | None = None) -> dict:
    width, height, luma = decode_png_luma(frame)
    blank, variance = is_blank_frame(width, height, luma)
    digest = dhash64(width, height, luma)
    frozen = (not blank) and is_frozen_hash(previous_hash, digest)
    return {
        'blank': blank,
        'frozen': frozen,
        'variance': variance,
        'dhash': digest,
        'width': width,
        'height': height,
    }


def display_is_dynamic(config: dict | None) -> bool:
    """Frozen checks run only when the display is marked dynamic and not static."""
    if not isinstance(config, dict):
        return False
    dynamic = config.get('dynamic') is True
    static = config.get('watchdog_static') is True
    return dynamic and not static


def _config_for_display(cache_dir: Path, display_index: int) -> dict:
    name = 'client-config.json' if display_index == 0 else f'display-config-{display_index}.json'
    data = _read_json_file(Path(cache_dir) / name, {}, maximum=1 << 20)
    return data if isinstance(data, dict) else {}


def _display_record(cache_dir: Path, display_index: int) -> dict:
    data = _read_json_file(Path(cache_dir) / f'display-{display_index}.json', {}, maximum=1 << 20)
    return data if isinstance(data, dict) else {}


def list_enabled_displays(cache_dir: Path) -> list[dict]:
    displays = []
    cache_dir = Path(cache_dir)
    for index in range(8):
        record = _display_record(cache_dir, index)
        if not record:
            continue
        enabled = record.get('enabled')
        connected = record.get('connected')
        if enabled is False or connected is False:
            continue
        connector = record.get('connector')
        if not isinstance(connector, str) or not connector:
            continue
        displays.append({
            'display': index,
            'connector': connector,
            'enabled': True,
        })
    return displays


def display_intentionally_asleep(cache_dir: Path, display_index: int, power_state: str | None) -> bool:
    if power_state == 'off':
        return True
    intent = _read_json_file(display_power_intent_path(cache_dir, display_index), {})
    if isinstance(intent, dict) and intent.get('state') in {'off', 'sleep'}:
        return True
    return False


def empty_display_state(display_index: int) -> dict:
    return {
        'display': int(display_index),
        'status': HEALTH_OK,
        'since': None,
        'consecutive_bad': 0,
        'last_sample_at': None,
        'last_recovery_at': None,
        'recoveries_last_hour': 0,
        'recovery_times': [],
        'reason': None,
        'last_dhash': None,
        'last_bad_kind': None,
    }


def _prune_recoveries(times: list, now: float) -> list[float]:
    kept = []
    for value in times or []:
        try:
            stamp = float(value)
        except (TypeError, ValueError):
            continue
        if now - stamp < 3600:
            kept.append(stamp)
    return kept


def apply_sample(
    state: dict,
    *,
    now: float,
    sleeping: bool,
    blank: bool,
    frozen: bool,
    check_frozen: bool,
    adopted: bool,
    dhash: int | None = None,
    reason: str | None = None,
) -> dict:
    """Advance one display's hysteresis state from a single sample."""
    next_state = dict(state)
    next_state['last_sample_at'] = utc_now_iso(now)
    next_state['recovery_times'] = _prune_recoveries(next_state.get('recovery_times') or [], now)
    next_state['recoveries_last_hour'] = len(next_state['recovery_times'])
    if dhash is not None:
        next_state['last_dhash'] = int(dhash)

    if not adopted:
        next_state.update({
            'status': HEALTH_OK,
            'since': None,
            'consecutive_bad': 0,
            'reason': 'waiting for adoption',
            'last_bad_kind': None,
        })
        return next_state

    if sleeping:
        if next_state.get('status') != HEALTH_SLEEPING:
            next_state['since'] = utc_now_iso(now)
        next_state.update({
            'status': HEALTH_SLEEPING,
            'consecutive_bad': 0,
            'reason': reason or 'display is intentionally powered off or sleeping',
            'last_bad_kind': None,
        })
        return next_state

    bad_kind = None
    if blank:
        bad_kind = HEALTH_BLANK
    elif check_frozen and frozen:
        bad_kind = HEALTH_FROZEN

    if bad_kind is None:
        next_state.update({
            'status': HEALTH_OK,
            'since': None,
            'consecutive_bad': 0,
            'reason': None,
            'last_bad_kind': None,
        })
        return next_state

    consecutive = int(next_state.get('consecutive_bad') or 0) + 1
    next_state['consecutive_bad'] = consecutive
    next_state['last_bad_kind'] = bad_kind
    next_state['reason'] = reason or (
        'near-uniform frame' if bad_kind == HEALTH_BLANK else 'identical consecutive frames'
    )
    if consecutive < WATCHDOG_HYSTERESIS_SAMPLES:
        if next_state.get('status') not in {HEALTH_BLANK, HEALTH_FROZEN, HEALTH_RECOVERING}:
            next_state['status'] = HEALTH_OK
            next_state['since'] = None
        return next_state

    if next_state.get('status') not in {bad_kind, HEALTH_RECOVERING}:
        next_state['since'] = utc_now_iso(now)
    next_state['status'] = bad_kind
    return next_state


def should_recover(state: dict, now: float) -> bool:
    if int(state.get('consecutive_bad') or 0) < WATCHDOG_HYSTERESIS_SAMPLES:
        return False
    if state.get('status') not in {HEALTH_BLANK, HEALTH_FROZEN, HEALTH_RECOVERING}:
        return False
    times = _prune_recoveries(state.get('recovery_times') or [], now)
    if len(times) >= WATCHDOG_MAX_RECOVERIES_PER_HOUR:
        return False
    last = state.get('last_recovery_at')
    if last:
        try:
            last_stamp = datetime.datetime.fromisoformat(str(last).replace('Z', '+00:00')).timestamp()
        except ValueError:
            last_stamp = 0.0
        # Wait for another hysteresis window after a recovery before trying again.
        if now - last_stamp < WATCHDOG_INTERVAL_SECONDS * WATCHDOG_HYSTERESIS_SAMPLES:
            return False
    return True


def mark_recovery(state: dict, now: float, ok: bool, message: str | None = None) -> dict:
    next_state = dict(state)
    times = _prune_recoveries(next_state.get('recovery_times') or [], now)
    times.append(now)
    next_state['recovery_times'] = times
    next_state['recoveries_last_hour'] = len(times)
    next_state['last_recovery_at'] = utc_now_iso(now)
    next_state['status'] = HEALTH_RECOVERING if ok else (next_state.get('last_bad_kind') or HEALTH_BLANK)
    next_state['consecutive_bad'] = 0
    if message:
        next_state['reason'] = message
    elif ok:
        next_state['reason'] = 'tier 1 restart_renderer'
    return next_state


def report_health(status: str | None) -> str:
    if status == HEALTH_RECOVERING:
        return HEALTH_BLANK
    if status in {HEALTH_OK, HEALTH_BLANK, HEALTH_FROZEN, HEALTH_SLEEPING}:
        return status
    return HEALTH_OK


def serialize_watchdog_report(state: dict | None, now: float | None = None) -> dict | None:
    if not isinstance(state, dict):
        return None
    now = time.time() if now is None else now
    updated_at = state.get('updated_at')
    try:
        updated_stamp = datetime.datetime.fromisoformat(str(updated_at).replace('Z', '+00:00')).timestamp()
    except Exception:
        return None
    if now - updated_stamp > WATCHDOG_STATE_MAX_AGE_SECONDS:
        return None
    displays = []
    for entry in state.get('displays') or []:
        if not isinstance(entry, dict):
            continue
        try:
            display = int(entry.get('display'))
        except (TypeError, ValueError):
            continue
        status = entry.get('status')
        health = report_health(status if isinstance(status, str) else None)
        if status == HEALTH_RECOVERING and entry.get('last_bad_kind') in {HEALTH_BLANK, HEALTH_FROZEN}:
            health = entry.get('last_bad_kind')
        item = {
            'display': display,
            'health': health,
            'since': entry.get('since'),
            'last_recovery_at': entry.get('last_recovery_at'),
            'recoveries_last_hour': int(entry.get('recoveries_last_hour') or 0),
        }
        if entry.get('reason'):
            item['reason'] = entry.get('reason')
        displays.append(item)
    displays.sort(key=lambda item: item['display'])
    return {
        'displays': displays,
        'updated_at': updated_at,
    }


def load_watchdog_state(cache_dir: Path) -> dict:
    data = _read_json_file(watchdog_state_path(cache_dir), {})
    return data if isinstance(data, dict) else {}


def save_watchdog_state(cache_dir: Path, state: dict) -> None:
    _atomic_write_text(watchdog_state_path(cache_dir), json.dumps(state, indent=2), mode=0o600)


def load_watchdog_report(cache_dir: Path, now: float | None = None) -> dict | None:
    return serialize_watchdog_report(load_watchdog_state(cache_dir), now=now)


def wayland_env() -> dict[str, str]:
    env = os.environ.copy()
    runtime = env.get('XDG_RUNTIME_DIR')
    if not runtime:
        for candidate in ('/run/board', f"/run/user/{os.getuid()}"):
            if Path(candidate).is_dir():
                runtime = candidate
                env['XDG_RUNTIME_DIR'] = candidate
                break
    if runtime and not env.get('WAYLAND_DISPLAY'):
        sockets = sorted(p for p in Path(runtime).glob('wayland-*') if p.is_socket())
        if sockets:
            env['WAYLAND_DISPLAY'] = sockets[0].name
    return env


def capture_display_png(connector: str, env: dict[str, str] | None = None) -> bytes:
    if shutil.which('grim') is None:
        raise RuntimeError('grim is not installed')
    process = subprocess.Popen(
        ['grim', '-o', connector, '-'],
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        env=env or wayland_env(),
    )
    assert process.stdout is not None
    try:
        frame = process.stdout.read(MAX_WATCHDOG_FRAME_BYTES + 1)
        returncode = process.wait(timeout=20)
    except Exception:
        process.kill()
        process.wait(timeout=1)
        raise
    finally:
        process.stdout.close()
    if returncode != 0 or not frame:
        raise RuntimeError('grim could not capture the display')
    if len(frame) > MAX_WATCHDOG_FRAME_BYTES:
        raise RuntimeError('grim capture exceeded the watchdog frame bound')
    return frame


def _previous_display_state(state: dict, display_index: int) -> dict:
    for entry in state.get('displays') or []:
        if isinstance(entry, dict) and entry.get('display') == display_index:
            merged = empty_display_state(display_index)
            merged.update(entry)
            return merged
    return empty_display_state(display_index)


def run_watchdog_tick(
    cache_dir: Path,
    *,
    adopted: bool,
    now: float | None = None,
    capture_fn=None,
    recover_fn=None,
    power_state_fn=None,
    preview_alive_fn=None,
) -> dict:
    """Sample every enabled display once and persist watchdog state."""
    cache_dir = Path(cache_dir)
    now = time.time() if now is None else now
    capture_fn = capture_fn or capture_display_png
    previous = load_watchdog_state(cache_dir)
    displays_out = []
    try:
        with exclusive_lock(tick_lock_path(cache_dir), timeout=0.2):
            for display in list_enabled_displays(cache_dir):
                index = display['display']
                connector = display['connector']
                current = _previous_display_state(previous, index)
                power_state = None
                if power_state_fn is not None:
                    try:
                        power_state = power_state_fn(connector)
                    except Exception:
                        power_state = None
                sleeping = display_intentionally_asleep(cache_dir, index, power_state)
                config = _config_for_display(cache_dir, index)
                check_frozen = display_is_dynamic(config)
                if not adopted:
                    displays_out.append(apply_sample(
                        current, now=now, sleeping=False, blank=False, frozen=False,
                        check_frozen=False, adopted=False,
                    ))
                    continue
                if sleeping:
                    displays_out.append(apply_sample(
                        current, now=now, sleeping=True, blank=False, frozen=False,
                        check_frozen=False, adopted=True,
                    ))
                    continue
                frame = None
                preview_alive = False
                if preview_alive_fn is not None:
                    try:
                        preview_alive = bool(preview_alive_fn(index))
                    except Exception:
                        preview_alive = False
                if preview_alive:
                    frame = read_fresh_preview_frame(cache_dir, index, now=now)
                if frame is None:
                    try:
                        with capture_lock(cache_dir, index, timeout=1.0):
                            frame = capture_fn(connector)
                    except TimeoutError:
                        current['last_sample_at'] = utc_now_iso(now)
                        current['reason'] = 'capture skipped because preview holds the display lock'
                        displays_out.append(current)
                        continue
                    except Exception as exc:
                        current['last_sample_at'] = utc_now_iso(now)
                        current['reason'] = f'capture failed: {exc}'
                        displays_out.append(current)
                        continue
                try:
                    analysis = analyze_png(frame, previous_hash=current.get('last_dhash'))
                except Exception as exc:
                    current['last_sample_at'] = utc_now_iso(now)
                    current['reason'] = f'analysis failed: {exc}'
                    displays_out.append(current)
                    continue
                current = apply_sample(
                    current,
                    now=now,
                    sleeping=False,
                    blank=analysis['blank'],
                    frozen=analysis['frozen'],
                    check_frozen=check_frozen,
                    adopted=True,
                    dhash=analysis['dhash'],
                )
                if recover_fn is not None and should_recover(current, now):
                    try:
                        ok, message = recover_fn(index)
                    except Exception as exc:
                        ok, message = False, str(exc)
                    current = mark_recovery(current, now, bool(ok), message if isinstance(message, str) else None)
                    if not ok and current.get('recoveries_last_hour', 0) >= WATCHDOG_MAX_RECOVERIES_PER_HOUR:
                        current['reason'] = 'tier 1 recovery budget exhausted'
                elif (
                    int(current.get('consecutive_bad') or 0) >= WATCHDOG_HYSTERESIS_SAMPLES
                    and len(_prune_recoveries(current.get('recovery_times') or [], now)) >= WATCHDOG_MAX_RECOVERIES_PER_HOUR
                ):
                    current['reason'] = current.get('reason') or 'tier 1 recovery budget exhausted'
                displays_out.append(current)
            state = {
                'displays': displays_out,
                'updated_at': utc_now_iso(now),
            }
            save_watchdog_state(cache_dir, state)
            return state
    except TimeoutError:
        return previous if previous else {'displays': [], 'updated_at': utc_now_iso(now)}
