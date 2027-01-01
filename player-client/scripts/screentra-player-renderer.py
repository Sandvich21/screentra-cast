#!/usr/bin/env python3
"""Screentra Cast cached player renderer.

Serves a local browser renderer from cached heartbeat config/layout files.
This lets a player continue displaying its assigned layout when the server or LAN is unavailable.
"""
import argparse
import html
import json
import mimetypes
import os
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
import socket
import ssl
import stat
import tempfile
import time
import hashlib
import hmac
import secrets
import base64
import threading
import selectors
import tarfile
import math
import shutil
import signal
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import importlib.util

MAX_REQUEST_BODY_BYTES = 1 << 20
MAX_JSON_FILE_BYTES = 1 << 20
MAX_DATA_PROXY_BYTES = 4 * 1024 * 1024
MAX_BACKUP_DOWNLOAD_BYTES = 256 * 1024 * 1024
MAX_CACHED_ASSET_BYTES = 16 * 1024 * 1024
MAX_MEDIA_CACHE_BYTES = 512 * 1024 * 1024
MAX_INPUT_DEVICE_FILE_BYTES = 256 * 1024
MAX_TOUCH_DEVICES = 128
MAX_DISPLAY_OUTPUTS = 32
MAX_TOUCH_NAME_BYTES = 128
MAX_SYSTEM_METRICS_BYTES = 64 * 1024
MAX_GPU_HELPER_OUTPUT_BYTES = 64 * 1024
MAX_ERROR_BYTES = 512
MAX_STATIC_HTML_BYTES = 2 * 1024 * 1024
WEATHER_ICON_SLUGS = frozenset({
    'clear-day', 'clear-night', 'mostly-clear-day', 'mostly-clear-night',
    'partly-cloudy-day', 'partly-cloudy-night', 'overcast-day', 'overcast-night',
    'fog-day', 'fog-night', 'overcast-day-fog', 'overcast-night-fog',
    'drizzle', 'extreme-drizzle', 'rain', 'extreme-rain', 'snow', 'extreme-snow',
    'partly-cloudy-day-rain', 'partly-cloudy-night-rain',
    'overcast-day-rain', 'overcast-night-rain', 'extreme-day-rain',
    'extreme-night-rain', 'thunderstorms-day', 'thunderstorms-night',
    'thunderstorms-day-hail', 'thunderstorms-night-hail',
    'extreme-thunderstorms-day', 'extreme-thunderstorms-night',
})


def _bound_text(value: str | None, maximum: int) -> str:
    if value is None:
        return ''
    encoded = str(value).encode('utf-8', errors='replace')
    return encoded[:maximum].decode('utf-8', errors='ignore')


def _geometry_is_fraction(x, y, w, h) -> bool:
    """Fractions iff all values are finite and in [0,1]; 1 is included and negative, missing or >1 means percent.

    A 1%×1% top-left widget is indistinguishable from a full-canvas fraction (accepted because editor minimum size
    exceeds 1%); all-zero is fractional, though callers keep their positive-size rescale guard.
    """
    return all(math.isfinite(value) and 0 <= value <= 1 for value in (x, y, w, h))


def _read_bounded_path(path: Path, maximum: int) -> str:
    with path.open('rb') as handle:
        return handle.read(maximum).decode('utf-8', errors='replace')


def client_pairing_code(client_id):
    """Return the short physical-confirmation code for a client ID."""
    digest = hashlib.sha256(b'screentra-cast-pairing-v1\0' + str(client_id).encode('utf-8')).digest()
    return f'{int.from_bytes(digest[:4], "big") % 1_000_000:06d}'


def _ensure_real_directory(path: Path, create: bool = False) -> bool:
    absolute = Path(os.path.abspath(os.fspath(path)))
    current = Path(absolute.anchor)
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
            raise ValueError('renderer cache directory is not a real directory')
    return True


def _read_real_file(path: Path, maximum: int = MAX_JSON_FILE_BYTES) -> bytes:
    absolute = Path(os.path.abspath(os.fspath(path)))
    current = Path(absolute.anchor)
    for part in absolute.parts[1:]:
        current /= part
        metadata = os.lstat(current)
        if stat.S_ISLNK(metadata.st_mode):
            raise ValueError('renderer cache path contains a symlink')
    descriptor = os.open(absolute, os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0))
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > maximum:
            raise ValueError('renderer cache file is not bounded')
        raw = os.read(descriptor, maximum + 1)
    finally:
        os.close(descriptor)
    if len(raw) > maximum:
        raise ValueError('renderer cache file exceeds its bound')
    return raw


def _atomic_write_text(path: Path, text: str, mode: int = 0o600) -> None:
    _ensure_real_directory(path.parent, create=True)
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=f'.{path.name}.', suffix='.tmp', dir=str(path.parent)
    )
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, 'w', encoding='utf-8') as handle:
            handle.write(text)
        os.chmod(temporary, mode)
        os.replace(temporary, path)
        temporary = None
    finally:
        if temporary is not None:
            try:
                temporary.unlink()
            except FileNotFoundError:
                pass


def _read_json_file(path: Path, default):
    try:
        return _parse_request_json(_read_real_file(path).decode('utf-8'))
    except Exception:
        return default


def _reject_duplicate_json_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('duplicate JSON object key')
        result[key] = value
    return result


def _parse_request_json(text: str) -> dict:
    value = json.loads(
        text,
        object_pairs_hook=_reject_duplicate_json_keys,
        parse_constant=lambda _: (_ for _ in ()).throw(ValueError('non-standard JSON constant')),
    )
    if not isinstance(value, dict):
        raise ValueError('request JSON must be an object')
    return value


def _require_request_fields(payload: dict, allowed: set[str]) -> None:
    unknown = set(payload) - allowed
    if unknown:
        raise ValueError('request contains unsupported fields')


def _validate_login_payload(payload: dict) -> tuple[str, str]:
    username = payload.get('username')
    password = payload.get('password')
    if not isinstance(username, str) or not 1 <= len(username) <= 128:
        raise ValueError('username must be a bounded string')
    if not isinstance(password, str) or not 1 <= len(password) <= 256:
        raise ValueError('password must be a bounded string')
    return username, password


def _request_body(handler) -> str:
    raw_length = handler.headers.get('Content-Length')
    if raw_length is None:
        length = 0
    else:
        try:
            length = int(raw_length)
        except (TypeError, ValueError):
            raise ValueError('invalid Content-Length')
    if length < 0:
        raise ValueError('invalid Content-Length')
    if length > MAX_REQUEST_BODY_BYTES:
        raise OverflowError('request body too large')
    return handler.rfile.read(length).decode('utf-8') if length else '{}'


# === no-layout & touchscreen endpoints =====================================
import urllib.request as _ur
import subprocess as _sp
from datetime import datetime as _dt, timezone as _tz


def _iso_now() -> str:
    return _dt.now(_tz.utc).isoformat()

# Linux input.h ABS_* bit numbers. The EV_ABS bitmask in /proc/bus/input/devices
# (B: ABS=...) is a hex bitmask, so we test these by reading the bit at position
# N. These are the canonical "this is a touchscreen / multi-touch surface" bits.
_ABS_MT_POSITION_X = 53
_ABS_MT_POSITION_Y = 54
_ABS_MT_SLOT       = 47
_ABS_MT_TOUCH_MAJOR = 48
_ABS_X = 0
_ABS_Y = 1


def _udev_has_touchscreen_property(dev_path: str) -> bool:
    """Return True if udev marks dev_path as a touchscreen.

    udev sets ID_INPUT_TOUCHSCREEN=1 via libinput for any device that
    libinput classifies as a touchscreen. This is the most reliable
    detection: it works for HID-class, USB-class, and I2C-HID devices
    regardless of the device name.
    """
    try:
        completed = _sp.run(
            ['udevadm', 'info', '--query=property', '--name=' + dev_path],
            stdout=_sp.PIPE, stderr=_sp.DEVNULL, timeout=2, text=True, check=False,
        )
        out = _bound_text(completed.stdout or '', MAX_INPUT_DEVICE_FILE_BYTES)
        for line in out.splitlines():
            if line.startswith('ID_INPUT_TOUCHSCREEN=1'):
                return True
    except Exception:
        return False
    return False


def _is_touch_bitmask(abs_bits: str) -> bool:
    """True if the ABS= hex bitmask indicates a touchscreen."""
    try:
        bits = int(abs_bits, 16)
    except (TypeError, ValueError):
        return False
    has_mt = (
        (bits >> _ABS_MT_POSITION_X) & 1
        and (bits >> _ABS_MT_POSITION_Y) & 1
        and (bits >> _ABS_MT_SLOT) & 1
    )
    has_single = (
        (bits >> _ABS_X) & 1
        and (bits >> _ABS_Y) & 1
    )
    return has_mt or has_single


def _is_touch_eligible(d: dict) -> bool:
    """Combine multiple signals to decide whether a device is a touchscreen.

    In order of trust:
      1. udev's ID_INPUT_TOUCHSCREEN — set by libinput, the project standard.
      2. ABS bitmask contains ABS_MT_POSITION_X/Y/_SLOT (multi-touch surface).
      3. The kernel name contains "Touch" or "touch" (some vendors put it in name).
    Each handler event path is checked independently so a multi-function device
    (e.g. USB audio + touch) is offered correctly.
    """
    hs = (d.get('handlers') or '').split()
    absbits = d.get('abs') or ''
    name = d.get('name') or ''
    has_touch_name = 'Touch' in name or 'touch' in name.lower()
    has_touch_abs  = _is_touch_bitmask(absbits)
    for h in hs:
        if not h.startswith('event'):
            continue
        if _udev_has_touchscreen_property('/dev/input/' + h):
            return True
        if has_touch_abs or has_touch_name:
            return True
    return False


def _nl_detect_touch_devices():
    devs = []
    p = Path('/proc/bus/input/devices')
    if not p.exists():
        return devs
    try:
        raw_devices = _read_real_file(p, MAX_INPUT_DEVICE_FILE_BYTES).decode('utf-8', errors='replace')
    except Exception:
        return devs
    cur = {}
    for line in raw_devices.splitlines():
        if not line.strip():
            if cur:
                devs.append(cur); cur = {}
            continue
        if line.startswith('N:'):
            cur['name'] = _bound_text(line.split('N:', 1)[1].strip().lstrip('Name=').strip('"'), MAX_TOUCH_NAME_BYTES)
        elif line.startswith('H:'):
            cur.setdefault('handlers', '')
            cur['handlers'] += ' ' + line.split('H:', 1)[1].strip()
        elif line.startswith('B:') and 'EV=' in line:
            try:
                cur['ev'] = line.split('B:EV=', 1)[1].split()[0]
            except Exception:
                cur['ev'] = ''
        elif line.startswith('B:') and 'ABS=' in line:
            try:
                cur['abs'] = line.split('B:ABS=', 1)[1].split()[0]
            except Exception:
                cur['abs'] = ''
    if cur:
        devs.append(cur)
    out = []
    for d in devs:
        hs = (d.get('handlers') or '').split()
        absbits = d.get('abs') or ''
        ev = d.get('ev') or ''
        name = d.get('name') or '?'
        if not hs or not _is_touch_eligible(d):
            continue
        for h in hs:
            if not h.startswith('event'):
                continue
            dev_path = '/dev/input/' + h
            recommended = _udev_has_touchscreen_property(dev_path)
            reason = 'udev ID_INPUT_TOUCHSCREEN=1'
            if not recommended and (has_touch_abs := _is_touch_bitmask(absbits)):
                recommended = True
                reason = 'ABS_MT_POSITION_X/Y/_SLOT multi-touch surface'
            elif not recommended and ('Touch' in name or 'touch' in name.lower()):
                recommended = True
                reason = 'name contains "Touch"'
            out.append({
                'name': name,
                'path': dev_path,
                'type': 'touchscreen' if recommended else 'input',
                'recommended': recommended,
                'reason': reason,
            })
            if len(out) >= MAX_TOUCH_DEVICES:
                return out
    out.sort(key=lambda x: (not x['recommended'], x['name']))
    return out

def _lan_ip_for_admin(server_url: str | None) -> str | None:
    try:
        parsed = urllib.parse.urlparse(server_url or '')
        host = parsed.hostname
        port = parsed.port or (443 if parsed.scheme == 'https' else 3000)
        if host:
            # Prefer a UDP route lookup; it does not send packets but asks the
            # kernel which local source IP would reach the configured server.
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
                sock.settimeout(0.5)
                sock.connect((host, port))
                ip = sock.getsockname()[0]
                if ip and not ip.startswith('127.'):
                    return ip
    except Exception:
        pass
    try:
        completed = _sp.run(['hostname', '-I'], stdout=_sp.PIPE, stderr=_sp.DEVNULL, text=True, timeout=2, check=False)
        out = _bound_text(completed.stdout or '', 4096).split()
        for ip in out:
            if ip and not ip.startswith('127.') and ':' not in ip:
                return ip
    except Exception:
        pass
    return None

def _nl_status():
    cid_path = _client_install_dir() / 'client-id'
    try:
        client_id = _read_real_file(cid_path, 4096).decode('utf-8').strip() if cid_path.exists() else None
    except Exception:
        client_id = None
    server_url = _shared_current_server_url() or 'unknown'
    last_path = Handler.cache_dir / 'last-heartbeat.json'
    last_seen = connection = last_layout = None
    if last_path.exists():
        try:
            last = _read_json_file(last_path, {})
            last_seen = last.get('at')
            connection = last.get('connection', 'offline')
            last_layout = last.get('assigned_layout_id')
        except Exception:
            pass
    disp_path = Handler.cache_dir / f'display-{int(os.environ.get("RIPLEY_DISPLAY_INDEX", "0"))}.json'
    label = connector = resolution = None
    if disp_path.exists():
        try:
            d = _read_json_file(disp_path, {})
            label = d.get('label') or d.get('connector')
            connector = d.get('connector')
            w = d.get('width'); h = d.get('height')
            if w and h:
                resolution = f'{w}\u00d7{h}'
        except Exception:
            pass
    touch_pref = Handler.cache_dir / 'touch-device.json'
    selected = None
    if touch_pref.exists():
        try:
            selected = _read_json_file(touch_pref, {}).get('path')
        except Exception:
            pass
    devs = _nl_detect_touch_devices()
    touch_dev = None
    for d in devs:
        if d['path'] == selected:
            touch_dev = d['name']; break
    if not touch_dev and devs:
        touch_dev = devs[0]['name']
    display_index_for_layout = int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0'))
    layout_status_file = Handler.cache_dir / f'assigned-layout-display-{display_index_for_layout}.json'
    if display_index_for_layout == 0 and not layout_status_file.exists():
        layout_status_file = Handler.cache_dir / 'assigned-layout.json'
    if layout_status_file.exists():
        try:
            last_layout = _read_json_file(layout_status_file, {}).get('id')
        except Exception:
            pass
    else:
        last_layout = None
    lan_ip = _lan_ip_for_admin(server_url)
    return {
        'screentra_client_client': True,
        'client_installed': True,
        'client_id': client_id,
        'identity_source': 'persistent_client_id',
        'server_url': server_url,
        'hostname': socket.gethostname() if 'socket' in dir() else os.uname().nodename,
        'lan_ip': lan_ip,
        'admin_port': 3910,
        'admin_url': ('http://' + lan_ip + ':3910/') if lan_ip else None,
        'role': 'player',
        'port': int(os.environ.get('RIPLEY_RENDER_PORT', str(int(os.environ.get('RIPLEY_RENDER_BASE_PORT','3900')) + int(os.environ.get('RIPLEY_DISPLAY_INDEX','0'))))),
        'display_index': int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0')),
        'display_label': label,
        'display_connector': connector,
        'display_resolution': resolution,
        'last_seen': last_seen,
        'connection': connection or 'offline',
        'assigned_layout_id': last_layout,
        'touch_device': touch_dev,
        'touch_path': selected,
        'build': os.environ.get('RIPLEY_BUILD', 'dev'),
        'pairing_code': _status_pairing_code(client_id),
        'unadopted': _is_unadopted(),
    }


# === local admin / easy-setup page ===========================================

def _bounded_run(args, timeout=5, stdout_max=12000, stderr_max=4000, env=None):
    process = _sp.Popen(args, stdout=_sp.PIPE, stderr=_sp.PIPE, env=env)
    selector = selectors.DefaultSelector()
    assert process.stdout is not None and process.stderr is not None
    selector.register(process.stdout, selectors.EVENT_READ, ('stdout', stdout_max))
    selector.register(process.stderr, selectors.EVENT_READ, ('stderr', stderr_max))
    buffers = {'stdout': bytearray(), 'stderr': bytearray()}
    deadline = time.monotonic() + timeout
    try:
        while selector.get_map():
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise _sp.TimeoutExpired(args, timeout)
            for key, _ in selector.select(remaining):
                stream_name, maximum = key.data
                chunk = os.read(key.fileobj.fileno(), maximum + 1)
                if not chunk:
                    selector.unregister(key.fileobj)
                    key.fileobj.close()
                    continue
                buffers[stream_name].extend(chunk)
                if len(buffers[stream_name]) > maximum:
                    raise ValueError(f'{stream_name} exceeds its bound')
        returncode = process.wait(timeout=max(deadline - time.monotonic(), 0.001))
        return returncode, {
            name: bytes(value).decode('utf-8', errors='replace')
            for name, value in buffers.items()
        }
    except BaseException:
        if process.poll() is None:
            process.kill()
        try:
            process.wait(timeout=1)
        except Exception:
            pass
        raise
    finally:
        selector.close()
        for stream in (process.stdin, process.stdout, process.stderr):
            if stream is not None:
                try:
                    stream.close()
                except Exception:
                    pass


def _safe_run(args, timeout=5, env=None):
    try:
        code, output = _bounded_run(args, timeout=timeout, env=env)
        return {'ok': code == 0, 'code': code, 'stdout': output['stdout'], 'stderr': output['stderr']}
    except Exception as e:
        return {'ok': False, 'code': None, 'stdout': '', 'stderr': _bound_text(str(e), MAX_ERROR_BYTES)}

def _client_config_path() -> Path:
    return Handler.cache_dir.parent / 'config.json'

def _load_display_governance() -> dict:
    cfg = {'installer_detected_max_displays': 1, 'max_displays': None, 'last_detected_displays': []}
    try:
        path = _client_config_path()
        if path.exists():
            data = _read_json_file(path, {})
            if isinstance(data, dict):
                cfg.update({k: data.get(k) for k in cfg if k in data})
    except Exception as e:
        cfg['error'] = _bound_text(str(e), MAX_ERROR_BYTES)
    try:
        installer = max(int(cfg.get('installer_detected_max_displays') or 1), 1)
    except Exception:
        installer = 1
    override = cfg.get('max_displays')
    try:
        active = min(installer, max(int(override), 1)) if override is not None else installer
    except Exception:
        active = installer
    cfg['installer_detected_max_displays'] = installer
    cfg['active_max_displays'] = max(1, min(active, 4))
    cfg['config_path'] = str(_client_config_path())
    return cfg

def _load_client_config() -> dict:
    path = _client_config_path()
    try:
        if path.exists():
            data = _read_json_file(path, {})
            if isinstance(data, dict):
                return data
    except Exception:
        pass
    return {}

def _write_client_config(cfg: dict) -> None:
    path = _client_config_path()
    _ensure_real_directory(path.parent, create=True)
    _atomic_write_text(path, json.dumps(cfg, indent=2))

def _write_display_count(max_displays) -> dict:
    cfg = _load_client_config()
    installer = max(int(cfg.get('installer_detected_max_displays') or 1), 1)
    override = None if max_displays is None else max(1, min(int(max_displays), installer, 4))
    cfg['installer_detected_max_displays'] = installer
    cfg['max_displays'] = override
    cfg.setdefault('last_detected_displays', [])
    _write_client_config(cfg)
    pending = Handler.cache_dir / 'pending-command.json'
    _ensure_real_directory(pending.parent, create=True)
    _atomic_write_text(pending, json.dumps({'action':'set_display_count','payload':{'max_displays': override},'requested_at':_iso_now(),'requested_by':'local-admin'}, indent=2))
    _safe_run(['systemctl', '--user', 'restart', 'screentra-client-heartbeat.service'], timeout=6)
    actor = _safe_run(['systemctl', '--user', 'start', 'screentra-client-actor.service'], timeout=6)
    gov = _load_display_governance()
    return {'ok': True, 'max_displays': override, 'active_max_displays': gov['active_max_displays'], 'installer_detected_max_displays': installer, 'actor_start': actor}

def _resolve_touch_name(device_path: str | None, device_name: str | None = None) -> str | None:
    if device_name:
        return str(device_name)
    for dev in _nl_detect_touch_devices():
        if dev.get('path') == device_path:
            return dev.get('name')
    return None

def _display_connectors_for_indexes(indexes: list[int]) -> list[str]:
    cfg = _load_client_config()
    displays = cfg.get('last_detected_displays') or []
    out = []
    for idx in indexes:
        for d in displays:
            try:
                if int(d.get('display_index', -1)) == int(idx):
                    c = d.get('connector') or d.get('label')
                    if c and c not in out:
                        out.append(str(c))
                    break
            except Exception:
                continue
    if not out:
        wlr = _wlr_outputs()
        wlr.sort(key=lambda o: o.get('name') or '')
        for idx in indexes:
            if 0 <= idx < len(wlr):
                c = wlr[idx].get('name')
                if c and c not in out:
                    out.append(str(c))
    return out

def _current_touch_binding() -> dict:
    cfg = _load_client_config()
    binding = cfg.get('touch_binding') if isinstance(cfg.get('touch_binding'), dict) else {}
    legacy = Handler.cache_dir / 'touch-device.json'
    if not binding and legacy.exists():
        try:
            path = _read_json_file(legacy, {}).get('path')
            if path:
                binding = {'device_path': path, 'device_name': _resolve_touch_name(path), 'target_display_indexes': [0], 'target_connectors': _display_connectors_for_indexes([0]), 'allow_joined_displays': False}
        except Exception:
            pass
    return binding or {'device_path': None, 'device_name': None, 'target_display_indexes': [0], 'target_connectors': _display_connectors_for_indexes([0]), 'allow_joined_displays': False}

def _validate_touch_device_path(dev_path: str | None) -> None:
    if dev_path is None:
        return
    if not isinstance(dev_path, str) or len(dev_path) > 256 or not dev_path.startswith('/dev/'):
        raise ValueError('touch device path is invalid')
    detected_paths = {
        device.get('path') for device in _nl_detect_touch_devices()
        if isinstance(device, dict) and isinstance(device.get('path'), str)
    }
    if dev_path not in detected_paths:
        raise ValueError('touch device path is not a detected touchscreen')


def _write_touch_binding(payload: dict) -> dict:
    cfg = _load_client_config()
    dev_path = payload.get('device_path') or payload.get('path')
    _validate_touch_device_path(dev_path)
    dev_name = _resolve_touch_name(dev_path)
    allow_joined = bool(payload.get('allow_joined_displays'))
    raw_indexes = payload.get('target_display_indexes') or payload.get('display_indexes') or payload.get('display_index') or [0]
    if not isinstance(raw_indexes, list):
        raw_indexes = [raw_indexes]
    indexes = []
    for v in raw_indexes:
        try:
            i = max(0, min(int(v), 3))
            if i not in indexes:
                indexes.append(i)
        except Exception:
            pass
    if not indexes:
        indexes = [0]
    if not allow_joined:
        indexes = indexes[:1]
    else:
        indexes = indexes[:2]
    binding = {
        'device_path': dev_path,
        'device_name': dev_name,
        'target_display_indexes': indexes,
        'target_connectors': _display_connectors_for_indexes(indexes),
        'allow_joined_displays': allow_joined,
        'updated_at': _iso_now(),
        'updated_by': payload.get('requested_by') or 'local-admin',
    }
    cfg['touch_binding'] = binding
    _write_client_config(cfg)
    if dev_path:
        _atomic_write_text(Handler.cache_dir / 'touch-device.json', json.dumps({'path': dev_path, 'name': dev_name}, indent=2))
    pending = Handler.cache_dir / 'pending-command.json'
    _ensure_real_directory(pending.parent, create=True)
    _atomic_write_text(pending, json.dumps({'action':'set_touch_binding','payload': binding,'requested_at':_iso_now(),'requested_by':'local-admin'}, indent=2))
    _safe_run(['systemctl', '--user', 'restart', 'screentra-client-heartbeat.service'], timeout=6)
    actor = _safe_run(['systemctl', '--user', 'start', 'screentra-client-actor.service'], timeout=6)
    return {'ok': True, 'touch_binding': binding, 'actor_start': actor}

def _service_state(name: str) -> dict:
    active = _safe_run(['systemctl', '--user', 'is-active', name], timeout=2)
    enabled = _safe_run(['systemctl', '--user', 'is-enabled', name], timeout=2)
    return {'name': name, 'active': (active['stdout'] or active['stderr']).strip(), 'enabled': (enabled['stdout'] or enabled['stderr']).strip(), 'active_ok': active['ok']}

def _system_service_state(name: str) -> dict:
    active = _safe_run(['sudo', '-n', 'systemctl', 'is-active', name], timeout=2)
    enabled = _safe_run(['sudo', '-n', 'systemctl', 'is-enabled', name], timeout=2)
    return {'name': name, 'active': (active['stdout'] or active['stderr']).strip(), 'enabled': (enabled['stdout'] or enabled['stderr']).strip(), 'active_ok': active['ok']}

def _sysfs_outputs() -> list[dict]:
    out = []
    root = Path('/sys/class/drm')
    try:
        for d in sorted(root.iterdir()):
            if '-' not in d.name:
                continue
            status = d / 'status'
            if not status.exists():
                continue
            state = _read_real_file(status, 64).decode('utf-8', errors='replace').strip()
            if state != 'connected':
                continue
            name = d.name.split('-', 1)[1]
            mode = None
            modes = d / 'modes'
            if modes.exists():
                first = (_read_real_file(modes, 4096).decode('utf-8', errors='replace').splitlines() or [''])[0]
                if 'x' in first:
                    try:
                        w, h = first.split('x', 1)[0], first.split('x', 1)[1].split()[0]
                        mode = {'width': int(w), 'height': int(h), 'source': 'sysfs'}
                    except Exception:
                        mode = {'label': first, 'source': 'sysfs'}
            out.append({'name': name, 'description': name, 'enabled': None, 'connected': True, 'position': {}, 'current_mode': mode, 'source': 'sysfs'})
            if len(out) >= MAX_DISPLAY_OUTPUTS:
                break
    except Exception:
        return []
    return out

def _wlr_outputs() -> list[dict]:
    env = {**os.environ, 'XDG_RUNTIME_DIR': os.environ.get('XDG_RUNTIME_DIR', f'/run/user/{os.getuid()}'), 'WAYLAND_DISPLAY': os.environ.get('WAYLAND_DISPLAY', 'wayland-0')}
    try:
        completed = _safe_run(['wlr-randr', '--json'], timeout=3, env=env)
        if completed.get('code') != 0:
            raise ValueError('wlr-randr failed')
        data = json.loads(
            _bound_text(completed.get('stdout') or '', MAX_JSON_FILE_BYTES),
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError('non-standard JSON constant')),
        )
        if not isinstance(data, list):
            raise ValueError('wlr-randr output is not a list')
        return [{'name': _bound_text(o.get('name'), 128), 'description': _bound_text(o.get('description'), 256), 'enabled': bool(o.get('enabled')), 'position': o.get('position') or {}, 'current_mode': next((m for m in o.get('modes', []) if m.get('current')), None)} for o in data[:MAX_DISPLAY_OUTPUTS] if isinstance(o, dict)]
    except Exception:
        return _sysfs_outputs()

def _read_tail(path: Path, max_bytes: int = 40000) -> str:
    try:
        data = _read_real_file(path, maximum=max(max_bytes, 4 * 1024 * 1024))
        return data.decode('utf-8', 'replace')[-max_bytes:]
    except Exception as e:
        return f'error reading {path}: {e}'

def _journal_tail(unit: str, lines: int = 160, system: bool = False) -> str:
    cmd = ['journalctl', '--no-pager', '-n', str(lines), '-u', unit]
    if system: cmd = ['sudo', '-n'] + cmd
    else: cmd.insert(1, '--user')
    r = _safe_run(cmd, timeout=6)
    return (r.get('stdout') or r.get('stderr') or '')[-40000:]

def _admin_logs(target: str) -> dict:
    install = Path.home() / '.local/share/screentra-client'
    state = Path.home() / '.local/state/screentra-client'
    cache = install / 'cache'
    targets = {
        'heartbeat': lambda: _journal_tail('screentra-client-heartbeat.service'),
        'actor': lambda: _journal_tail('screentra-client-actor.service'),
        'renderer0': lambda: _journal_tail('screentra-client-renderer@0.service'),
        'kiosk0': lambda: _journal_tail('screentra-cast-kiosk-kiosk@0.service', system=True),
        'launcher': lambda: _read_tail(state / 'kiosk-launcher.log'),
        'touch': lambda: _read_tail(Path('/tmp/ripley-touch-events.log')),
        'install': lambda: '\n\n'.join(_read_tail(p) for p in sorted(Path('/tmp').glob('player-client-*-install.log'))[-4:]),
        'heartbeat-cache': lambda: _read_tail(cache / 'last-heartbeat.json'),
    }
    if target == 'all': return {'target': target, 'logs': {k: fn() for k, fn in targets.items()}}
    fn = targets.get(target)
    if not fn: return {'target': target, 'error': 'unknown log target', 'valid_targets': sorted(targets)}
    return {'target': target, 'text': fn()}

def _ca_file() -> Path:
    env = os.environ.get('RIPLEY_CA_CERT')
    return Path(env) if env else Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt'

def _sha256_file(path: Path) -> str | None:
    try:
        return hashlib.sha256(_read_real_file(path, maximum=256 * 1024)).hexdigest()
    except Exception:
        return None

def _cert_info() -> dict:
    server_url = _shared_current_server_url() or ''
    ca = _ca_file()
    try:
        ca_data = _read_real_file(ca, maximum=256 * 1024)
    except Exception:
        ca_data = b''
    ca_exists = bool(ca_data)
    verify = {'ok': False, 'error': 'server or CA missing'}
    parsed = urllib.parse.urlparse(server_url) if server_url else None
    if parsed and parsed.hostname and ca_exists:
        port = parsed.port or (443 if parsed.scheme == 'https' else 80)
        try:
            if parsed.scheme == 'https':
                ctx = ssl.create_default_context(cadata=ca_data.decode('utf-8'))
                with socket.create_connection((parsed.hostname, port), timeout=5) as sock:
                    with ctx.wrap_socket(sock, server_hostname=parsed.hostname) as ssock:
                        cert = ssock.getpeercert()
                verify = {'ok': True, 'host': parsed.hostname, 'port': port, 'subject': cert.get('subject'), 'issuer': cert.get('issuer'), 'not_after': cert.get('notAfter'), 'san': cert.get('subjectAltName')}
            else:
                verify = {'ok': True, 'warning': 'server URL is not HTTPS'}
        except Exception as e:
            verify = {'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES), 'host': parsed.hostname, 'port': port}
    return {'server_url': server_url, 'ca_path': str(ca), 'ca_exists': ca_exists, 'ca_size': len(ca_data), 'ca_sha256': _sha256_file(ca), 'verify': verify, 'published_ca_url': (server_url + '/install/screentra-cast-signage-ca.crt') if server_url else ''}

def _refresh_ca_from_server() -> dict:
    server_url = _shared_current_server_url() or ''
    if not server_url: return {'ok': False, 'error': 'server file missing'}
    url = server_url + '/install/screentra-cast-signage-ca.crt'; out = _ca_file()
    try:
        ca_path = _ca_file()
        ca_data = _read_real_file(ca_path, maximum=256 * 1024)
        ctx = _ssl.create_default_context(cadata=ca_data.decode('utf-8'))
        with _ur.urlopen(url, context=ctx, timeout=10) as response:
            data = response.read(256 * 1024 + 1)
        if len(data) > 256 * 1024:
            return {'ok': False, 'error': 'downloaded CA exceeds the client limit', 'url': url}
        if len(data) < 200 or b'BEGIN CERTIFICATE' not in data:
            return {'ok': False, 'error': f'downloaded CA did not look like a certificate ({len(data)} bytes)', 'url': url}
        _ensure_real_directory(out.parent, create=True)
        _atomic_write_text(out, data.decode('utf-8'), mode=0o644)
        verify = _cert_info().get('verify')
        restart = _safe_run(['systemctl', '--user', 'restart', 'screentra-client-heartbeat.service', 'screentra-client-actor.service'], timeout=8)
        return {'ok': True, 'url': url, 'ca_path': str(out), 'bytes': len(data), 'sha256': _sha256_file(out), 'verify': verify, 'restart': restart}
    except Exception as e:
        return {'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES), 'url': url}



def _read_proc_stat_cpu() -> tuple[int, int] | None:
    try:
        parts = _read_bounded_path(Path('/proc/stat'), MAX_SYSTEM_METRICS_BYTES).splitlines()[0].split()[1:]
        vals = [int(x) for x in parts]
        idle = vals[3] + (vals[4] if len(vals) > 4 else 0)
        total = sum(vals)
        return total, idle
    except Exception:
        return None

def _cpu_usage_percent(sample_secs: float = 0.12) -> float | None:
    a = _read_proc_stat_cpu()
    if not a:
        return None
    time.sleep(sample_secs)
    b = _read_proc_stat_cpu()
    if not b:
        return None
    total_delta = b[0] - a[0]
    idle_delta = b[1] - a[1]
    if total_delta <= 0:
        return None
    return round(max(0.0, min(100.0, (1.0 - (idle_delta / total_delta)) * 100.0)), 1)

def _cpu_temp_c() -> float | None:
    candidates = []
    try:
        for z in Path('/sys/class/thermal').glob('thermal_zone*/temp'):
            typ = _read_bounded_path(z.parent.joinpath('type'), 256).strip().lower() if z.parent.joinpath('type').exists() else ''
            score = 0 if any(k in typ for k in ('cpu', 'x86_pkg_temp', 'k10temp', 'tctl', 'soc')) else 1
            candidates.append((score, z))
    except Exception:
        pass
    try:
        for z in Path('/sys/class/hwmon').glob('hwmon*/temp*_input'):
            label = ''
            label_path = z.with_name(z.name.replace('_input', '_label'))
            if label_path.exists():
                label = _read_bounded_path(label_path, 256).strip().lower()
            score = 0 if any(k in label for k in ('cpu', 'tctl', 'tdie', 'package', 'soc')) else 2
            candidates.append((score, z))
    except Exception:
        pass
    for _, path in sorted(candidates, key=lambda x: x[0]):
        try:
            raw = int(_read_bounded_path(path, 128).strip())
            c = raw / 1000.0 if raw > 1000 else float(raw)
            if -20.0 < c < 130.0:
                return round(c, 1)
        except Exception:
            continue
    return None

def _ram_usage() -> dict:
    info = {}
    try:
        for line in _read_bounded_path(Path('/proc/meminfo'), MAX_SYSTEM_METRICS_BYTES).splitlines():
            k, v = line.split(':', 1)
            info[k] = int(v.strip().split()[0]) * 1024
        total = info.get('MemTotal') or 0
        avail = info.get('MemAvailable') or 0
        used = max(0, total - avail)
        pct = round((used / total) * 100.0, 1) if total else None
        return {'total_bytes': total, 'used_bytes': used, 'available_bytes': avail, 'percent': pct}
    except Exception as e:
        return {'error': _bound_text(str(e), MAX_ERROR_BYTES)}

def _gpu_usage() -> dict:
    helper_dir = Path.home() / '.local/share/screentra-client'
    helper = next((p for p in (helper_dir / 'screentra-gpu-health.py', helper_dir / 'ripley-gpu-health.py') if p.exists()), helper_dir / 'screentra-gpu-health.py')
    if helper.exists():
        try:
            r = _sp.run([sys.executable, str(helper)], stdout=_sp.PIPE, stderr=_sp.PIPE, text=True, timeout=4, check=False)
            helper_stdout = _bound_text(r.stdout or '', MAX_GPU_HELPER_OUTPUT_BYTES)
            helper_stderr = _bound_text(r.stderr or '', MAX_GPU_HELPER_OUTPUT_BYTES)
            if helper_stdout.strip():
                data = json.loads(
                    helper_stdout.strip().splitlines()[-1],
                    parse_constant=lambda _: (_ for _ in ()).throw(ValueError('non-standard JSON constant')),
                )
                if helper_stderr.strip():
                    data.setdefault('stderr', helper_stderr.strip()[-500:])
                return data
            if helper_stderr.strip():
                return {'percent': None, 'device': None, 'source': str(helper), 'error': helper_stderr.strip()[-500:]}
        except Exception as e:
            return {'percent': None, 'device': None, 'source': str(helper), 'error': _bound_text(str(e), MAX_ERROR_BYTES)}
    # Fallback for partial/upgrading installs: generic DRM busy percent.
    out = {'percent': None, 'device': None, 'source': None, 'available': False, 'health': 'unknown', 'health_notes': ['GPU helper not installed yet']}
    try:
        for busy in sorted(Path('/sys/class/drm').glob('card*/device/gpu_busy_percent')):
            raw = _read_bounded_path(busy, 128).strip()
            out.update({'percent': float(raw), 'device': busy.parent.parent.name, 'source': str(busy), 'available': True, 'method': 'drm-gpu_busy_percent', 'health': 'ok'})
            return out
    except Exception as e:
        out['error'] = _bound_text(str(e), MAX_ERROR_BYTES)
    return out

def _system_metrics() -> dict:
    load = None
    try:
        load = os.getloadavg()
    except Exception:
        pass
    return {
        'cpu': {'percent': _cpu_usage_percent(), 'temp_c': _cpu_temp_c(), 'loadavg': load},
        'ram': _ram_usage(),
        'gpu': _gpu_usage(),
    }

def _client_backup_root() -> Path:
    p = Handler.cache_dir.parent / 'backups'
    _ensure_real_directory(p, create=True)
    return p

def _safe_tar_add(tar, path: Path, arcname: str, *, exclude_state: bool = True) -> int:
    """Add path to tar while excluding local identity/state/secrets.

    This is a software/config-shape backup, not a client clone. It intentionally
    skips cache/layouts, client_id, server URL, CA/certs/keys, auth sessions, and
    previously generated backups, and Chromium profiles so restoring it cannot impersonate the old box
    or overwrite target-server trust material.
    """
    added = 0
    deny_names = {'cache', 'admin-auth', 'backups', 'client-id', 'server', 'config.json'}
    deny_suffixes = ('.crt', '.key', '.pem', '.p12', '.pfx')
    try:
        if not path.exists():
            return 0
        if path.is_file():
            if exclude_state and (path.name in deny_names or path.name.endswith(deny_suffixes)):
                return 0
            tar.add(path, arcname=arcname, recursive=False)
            return 1
        for child in sorted(path.rglob('*')):
            rel = child.relative_to(path)
            parts = set(rel.parts)
            if exclude_state and (parts & deny_names):
                continue
            if exclude_state and any(str(part).startswith('chromium-profile') for part in rel.parts):
                continue
            if exclude_state and child.name.endswith(deny_suffixes):
                continue
            if child.is_file() or child.is_symlink():
                tar.add(child, arcname=str(Path(arcname) / rel), recursive=False)
                added += 1
    except Exception:
        return added
    return added

def _create_client_software_backup() -> dict:
    root = _client_backup_root()
    ts = _dt.now(_tz.utc).strftime('%Y%m%dT%H%M%SZ')
    host = socket.gethostname().replace('/', '-').replace(' ', '-')
    name = f'screentra-client-software-{host}-{ts}.tar.gz'
    out = root / name
    install = Path.home() / '.local/share/screentra-client'
    bindir = Path.home() / '.local/bin'
    user_units = Path.home() / '.config/systemd/user'
    manifest = {
        'created_at': _iso_now(),
        'hostname': socket.gethostname(),
        'kind': 'screentra-client-software-backup',
        'excluded_state': ['cache/', 'admin-auth/', 'backups/', 'chromium-profile*/', 'client-id', 'server', 'config.json', '*.crt', '*.key', '*.pem', '*.p12', '*.pfx'],
        'paths': [],
    }
    try:
        with tarfile.open(out, 'w:gz') as tar:
            n = _safe_tar_add(tar, install, 'screentra-client', exclude_state=True)
            manifest['paths'].append({'source': str(install), 'archive': 'screentra-client', 'files': n})
            helper_count = 0
            for helper in sorted(bindir.glob('ripley-*')):
                helper_count += _safe_tar_add(tar, helper, str(Path('local-bin') / helper.name), exclude_state=True)
            manifest['paths'].append({'source': str(bindir / 'ripley-*'), 'archive': 'local-bin/', 'files': helper_count})
            unit_count = 0
            for unit in sorted(user_units.glob('ripley-*.service')):
                unit_count += _safe_tar_add(tar, unit, str(Path('systemd-user') / unit.name), exclude_state=True)
            manifest['paths'].append({'source': str(user_units / 'ripley-*.service'), 'archive': 'systemd-user/', 'files': unit_count})
            for sys_unit in [Path('/etc/systemd/system/screentra-cast-kiosk-kiosk@.service')]:
                if sys_unit.exists():
                    manifest['paths'].append({'source': str(sys_unit), 'archive': str(Path('systemd-system') / sys_unit.name), 'files': _safe_tar_add(tar, sys_unit, str(Path('systemd-system') / sys_unit.name), exclude_state=True)})
            info = tarfile.TarInfo('MANIFEST.json')
            data = json.dumps(manifest, indent=2).encode()
            info.size = len(data)
            info.mtime = int(time.time())
            tar.addfile(info, fileobj=__import__('io').BytesIO(data))
        return {'ok': True, 'filename': name, 'path': str(out), 'bytes': out.stat().st_size, 'download_url': '/api/admin/client-backup/download?file=' + urllib.parse.quote(name), 'manifest': manifest}
    except Exception as e:
        try:
            if out.exists(): out.unlink()
        except Exception:
            pass
        return {'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES)}

def _reboot_device(confirm: bool = False) -> dict:
    """Schedule a device reboot after the HTTP response is sent.

    This endpoint is only reachable through the authenticated local admin port.
    Use sudo -n so a missing passwordless reboot rule fails immediately instead
    of hanging the renderer on a password prompt.
    """
    if not confirm:
        return {'ok': False, 'error': 'confirmation required'}
    def _run_reboot():
        try:
            _sp.Popen(['sudo', '-n', 'systemctl', 'reboot'], stdout=_sp.DEVNULL, stderr=_sp.DEVNULL)
        except Exception:
            pass
    # Quick permission probe that does not reboot.
    probe = _safe_run(['sudo', '-n', 'systemctl', '--help'], timeout=3)
    if not probe.get('ok'):
        return {'ok': False, 'error': 'sudo -n systemctl is not available for this user', 'probe': probe}
    threading.Timer(2.0, _run_reboot).start()
    return {'ok': True, 'scheduled': True, 'delay_seconds': 2, 'message': 'Device reboot scheduled.'}

def _admin_status() -> dict:
    base = _nl_status(); cache = Handler.cache_dir; install = cache.parent
    pending = install / 'pending-command.json'; result = cache / 'command-result.json'
    chromium = _safe_run(['pgrep', '-af', 'chromium.*127.0.0.1:390'], timeout=2)
    labwc = _safe_run(['pgrep', '-af', '^labwc'], timeout=2)
    services = [_system_service_state('screentra-client-heartbeat.service'), _system_service_state('screentra-client-actor.service'), _system_service_state('screentra-client-admin.service'), _system_service_state('screentra-cast-kiosk@0.service'), _system_service_state('screentra-cast-kiosk@1.service')]
    for svc in services:
        if svc.get('name') == 'screentra-client-actor.service' and svc.get('active') == 'inactive' and svc.get('enabled') == 'enabled':
            svc['active'] = 'ready'
            svc['active_ok'] = True
            svc['note'] = 'one-shot command actor; inactive means no pending command'
        if svc.get('name') == 'screentra-cast-kiosk-kiosk@1.service' and svc.get('active') == 'inactive' and svc.get('enabled') == 'disabled':
            svc['active'] = 'disabled'
            svc['active_ok'] = True
            svc['note'] = 'secondary kiosk output intentionally disabled while touchscreen-only mode is active'
    calibration = _read_json_file(cache / 'touch-calibration.json', [])
    pending_state = _read_json_file(pending, None)
    result_state = _read_json_file(result, None)
    return {'status': base, 'time': _iso_now(), 'uptime_seconds': time.monotonic(), 'auth': _auth_source(), 'metrics': _system_metrics(), 'display_governance': _load_display_governance(), 'services': services, 'processes': {'chromium': chromium.get('stdout', ''), 'labwc': labwc.get('stdout', '')}, 'outputs': _wlr_outputs(), 'touch': {'devices': _nl_detect_touch_devices(), 'binding': _current_touch_binding(), 'calibration': calibration}, 'ca': _cert_info(), 'command_state': {'pending_command': pending_state, 'last_result': result_state}}


# === local admin auth =========================================================

def _auth_dir() -> Path:
    p = Handler.cache_dir.parent / 'admin-auth'
    _ensure_real_directory(p, create=True)
    return p

def _auth_secret() -> bytes:
    p = _auth_dir() / 'session-secret'
    try:
        return _read_real_file(p, maximum=4096).strip()
    except FileNotFoundError:
        _atomic_write_text(p, secrets.token_urlsafe(32), mode=0o600)
        return _read_real_file(p, maximum=4096).strip()

def _password_hash(password: str, salt: str | None = None) -> str:
    salt = salt or secrets.token_hex(16)
    dk = hashlib.pbkdf2_hmac('sha256', password.encode(), salt.encode(), 120000)
    return 'pbkdf2_sha256$120000$' + salt + '$' + base64.b64encode(dk).decode()

def _verify_password(password: str, encoded: str) -> bool:
    try:
        if encoded.startswith('sha256:'):
            _prefix, salt, expected = encoded.split(':', 2)
            h = hashlib.sha256()
            h.update(salt.encode()); h.update(b':'); h.update(password.encode())
            return hmac.compare_digest(h.hexdigest(), expected)
        algo, rounds, salt, digest = encoded.split('$', 3)
        if algo != 'pbkdf2_sha256': return False
        dk = hashlib.pbkdf2_hmac('sha256', password.encode(), salt.encode(), int(rounds))
        return hmac.compare_digest(base64.b64encode(dk).decode(), digest)
    except Exception:
        return False

def _synced_users_path() -> Path:
    return Handler.cache_dir.parent / 'admin-users.json'

def _load_admin_users() -> list[dict]:
    path = _synced_users_path()
    if path.exists():
        try:
            data = _read_json_file(path, {})
            users = data.get('users') if isinstance(data, dict) else data
            if isinstance(users, list):
                return [u for u in users if isinstance(u, dict) and u.get('username') and (u.get('password_hash') or u.get('password'))]
        except Exception:
            pass
    return []

def _auth_source() -> dict:
    users = _load_admin_users()
    if users:
        try: synced_at = _read_json_file(_synced_users_path(), {}).get('synced_at')
        except Exception: synced_at = None
        return {'source': 'synced_server_users', 'fallback_default': False, 'user_count': len(users), 'synced_at': synced_at}
    return {'source': 'unprovisioned', 'fallback_default': False, 'user_count': 0, 'warning': 'No local admin users are provisioned; sync an operator account from the managed server.'}

def _check_login(username: str, password: str) -> tuple[bool, dict]:
    users = _load_admin_users()
    if users:
        for u in users:
            if hmac.compare_digest(str(u.get('username')), username):
                ph = u.get('password_hash')
                if ph and _verify_password(password, ph):
                    return True, {'username': username, 'source': 'synced_server_users'}
                if u.get('password') and hmac.compare_digest(str(u.get('password')), password):
                    return True, {'username': username, 'source': 'synced_server_users'}
        return False, {'error': 'invalid username or password', **_auth_source()}
    return False, {'error': 'local admin authentication is not provisioned', **_auth_source()}

def _make_session(username: str, source: str) -> str:
    exp = int(time.time()) + 12 * 3600
    nonce = secrets.token_urlsafe(12)
    body = f'{username}|{source}|{exp}|{nonce}'
    sig = hmac.new(_auth_secret(), body.encode(), hashlib.sha256).hexdigest()
    return base64.urlsafe_b64encode((body + '|' + sig).encode()).decode()

def _parse_cookie(header: str, name: str) -> str | None:
    for part in (header or '').split(';'):
        if '=' in part:
            k, v = part.strip().split('=', 1)
            if k == name: return v
    return None

def _session_user(cookie_header: str) -> dict | None:
    tok = _parse_cookie(cookie_header, 'ripley_admin_session')
    if not tok: return None
    try:
        raw = base64.urlsafe_b64decode(tok.encode()).decode()
        username, source, exp, nonce, sig = raw.rsplit('|', 4)
        body = f'{username}|{source}|{exp}|{nonce}'
        good = hmac.new(_auth_secret(), body.encode(), hashlib.sha256).hexdigest()
        if not hmac.compare_digest(sig, good): return None
        if int(exp) < int(time.time()): return None
        return {'username': username, 'source': source, 'expires_at': int(exp)}
    except Exception:
        return None

def _admin_login_html() -> str:
    src = _auth_source()
    warn = 'No local admin account is provisioned yet; sync an operator account from the managed server.' if not src.get('user_count') else 'Using synced server users.'
    return '<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Screentra Cast Admin Sign In</title><style>body{margin:0;background:#07111f;color:#e5eefc;font-family:system-ui,-apple-system,Segoe UI,sans-serif;display:grid;place-items:center;min-height:100vh}.card{width:min(430px,92vw);background:#0f172a;border:1px solid #243247;border-radius:18px;padding:24px;box-shadow:0 20px 70px rgba(0,0,0,.4)}h1{margin:0 0 8px}.muted{color:#91a4bf}.warn{border:1px solid rgba(245,158,11,.45);background:rgba(245,158,11,.08);border-radius:12px;padding:10px;margin:14px 0;color:#facc15}label{display:block;margin-top:12px;color:#91a4bf;font-size:12px;text-transform:uppercase;letter-spacing:.08em}input{width:100%;margin-top:6px;padding:12px;border-radius:10px;border:1px solid #243247;background:#07111f;color:#e5eefc;font-size:16px}button{width:100%;margin-top:16px;padding:12px;border:0;border-radius:999px;background:#38bdf8;color:#03131f;font-weight:900;font-size:15px}.err{color:#fca5a5;min-height:20px;margin-top:10px}</style></head><body><form class="card" id="f"><h1>Screentra Cast Admin</h1><div class="muted">Sign in to manage this local player.</div><div class="warn">'+warn+'</div><label>Username</label><input id="u" autocomplete="username" value="admin"><label>Password</label><input id="p" type="password" autocomplete="current-password" autofocus><button>Sign in</button><div class="err" id="e"></div></form><script>async function readJsonBounded(r,max=65536){const reader=r.body&&r.body.getReader?r.body.getReader():null;if(!reader)throw new Error("response body unavailable");const decoder=new TextDecoder();let total=0,text="";try{while(true){const p=await reader.read();if(p.done){text+=decoder.decode();return JSON.parse(text)}const v=p.value||new Uint8Array();total+=v.byteLength;if(total>max){try{await reader.cancel()}catch(_e){}throw new Error("response exceeds its size limit")}text+=decoder.decode(v,{stream:true})}}finally{reader.releaseLock()}}document.getElementById("f").addEventListener("submit",async ev=>{ev.preventDefault();e.textContent="Signing in…";try{const r=await fetch("/api/admin/auth/login",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({username:u.value,password:p.value})});const j=await readJsonBounded(r);if(r.ok&&j.ok){location.href="/"}else{e.textContent=j.error||"Login failed"}}catch(x){e.textContent=String(x)}});</script></body></html>'

def _admin_auth_payload(handler) -> dict:
    user = _session_user(handler.headers.get('Cookie', ''))
    return {'authenticated': bool(user), 'user': user, **_auth_source()}

def _csrf_allows_mutation(headers) -> bool:
    """Allow same-origin browser mutations; tolerate headerless local clients."""
    source = headers.get('Origin') or headers.get('Referer')
    if not source:
        return True
    try:
        parsed = urllib.parse.urlparse(source)
        host = str(headers.get('Host') or '').strip().lower()
        if not host or parsed.scheme != 'http' or parsed.netloc.lower() != host:
            return False
        return True
    except Exception:
        return False


def _admin_requires_auth(path: str) -> bool:
    if os.environ.get('RIPLEY_ADMIN_MODE', '').lower() not in ('1', 'true', 'yes'):
        return False
    if path in ('/api/admin/auth/login', '/api/admin/auth/status', '/login', '/login.html'):
        return False
    if path.startswith('/api/admin') or path in ('/', '/admin.html'):
        return True
    return False

def _mutation_requires_auth(path: str) -> bool:
    if path in ('/api/admin/auth/login', '/api/admin/auth/logout', '/api/admin/auth/status'):
        return False
    return path in ('/api/touchscreen/select', '/api/touch-calibration.json', '/api/client-config.json') or path.startswith('/api/admin/')

ADMIN_HTML = """<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Screentra Cast Player Admin</title><style>
:root{--bg:#07111f;--panel:#0f172a;--panel2:#111c31;--line:#26364f;--text:#e5eefc;--muted:#91a4bf;--ok:#22c55e;--warn:#f59e0b;--err:#ef4444;--accent:#38bdf8;--violet:#a78bfa}*{box-sizing:border-box}body{margin:0;background:radial-gradient(circle at top left,rgba(56,189,248,.14),transparent 34rem),linear-gradient(160deg,#07111f,#020617);color:var(--text);font:14px/1.45 system-ui,-apple-system,Segoe UI,sans-serif}.wrap{max-width:1380px;margin:0 auto;padding:24px}.top{display:flex;gap:16px;align-items:flex-start;justify-content:space-between;margin-bottom:18px}.title h1{margin:0;font-size:30px;letter-spacing:-.03em}.title p{margin:6px 0 0;color:var(--muted)}.pill{display:inline-flex;align-items:center;gap:6px;padding:5px 10px;border-radius:999px;border:1px solid var(--line);font-weight:900;font-size:12px;text-transform:uppercase;letter-spacing:.08em}.ok{color:var(--ok);border-color:rgba(34,197,94,.5)}.ready{color:#7dd3fc;border-color:rgba(125,211,252,.62);background:rgba(14,116,144,.12)}.disabled{color:#cbd5e1;border-color:rgba(203,213,225,.38);background:rgba(148,163,184,.10)}.warn{color:var(--warn);border-color:rgba(245,158,11,.5)}.err{color:var(--err);border-color:rgba(239,68,68,.5)}.muted{color:var(--muted)}.small{color:var(--muted);font-size:12px}.cards{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:12px;margin:14px 0 18px}.metric{background:linear-gradient(180deg,rgba(17,28,49,.96),rgba(15,23,42,.9));border:1px solid var(--line);border-radius:18px;padding:16px;box-shadow:0 14px 44px rgba(0,0,0,.24)}.metric .label{color:var(--muted);font-size:12px;text-transform:uppercase;letter-spacing:.08em}.metric .value{font-size:28px;font-weight:950;margin-top:7px;letter-spacing:-.04em}.metric .sub{color:var(--muted);margin-top:4px;min-height:20px}.bar{height:8px;background:#07111f;border-radius:999px;overflow:hidden;border:1px solid rgba(148,163,184,.18);margin-top:12px}.fill{height:100%;background:linear-gradient(90deg,var(--accent),var(--violet));width:0%}.sections{display:grid;gap:12px}.section,.panelcard{background:rgba(15,23,42,.9);border:1px solid var(--line);border-radius:16px;overflow:hidden;box-shadow:0 12px 38px rgba(0,0,0,.22)}.panelcard{padding:16px 18px 18px}.panelcard h2{margin:0 0 12px;font-size:16px}.fixed-panels{margin:14px 0 12px}details.section>summary{list-style:none;cursor:pointer;display:flex;align-items:center;justify-content:space-between;gap:12px;padding:16px 18px;font-weight:950;font-size:16px}details.section>summary::-webkit-details-marker{display:none}.chev{color:var(--muted);font-size:18px;transition:transform .16s ease}details[open] .chev{transform:rotate(90deg)}.body{border-top:1px solid var(--line);padding:16px 18px 18px;background:rgba(2,6,23,.16)}.kv{display:grid;grid-template-columns:170px 1fr;gap:8px 12px}.k{color:var(--muted);font-size:12px;text-transform:uppercase;letter-spacing:.06em}.v{word-break:break-word}.actions{display:flex;gap:8px;flex-wrap:wrap;margin-top:12px;align-items:center}button,select,a.btn{background:#17243a;color:var(--text);border:1px solid var(--line);border-radius:10px;padding:9px 11px;font-weight:800;text-decoration:none;cursor:pointer}button:hover,a.btn:hover,select:hover{border-color:var(--accent)}button.danger{background:rgba(127,29,29,.72);border-color:rgba(239,68,68,.65);color:#fecaca}.split{display:grid;grid-template-columns:1fr 1fr;gap:14px}.service{display:flex;align-items:center;justify-content:space-between;gap:12px;border-bottom:1px solid rgba(148,163,184,.12);padding:10px 0}.service:last-child{border-bottom:0}pre{margin:0;white-space:pre-wrap;word-break:break-word;max-height:420px;overflow:auto;background:#050b14;border:1px solid #182338;border-radius:10px;padding:12px;color:#cbd5e1}.logbar{display:flex;gap:8px;margin-bottom:10px;flex-wrap:wrap}.statusline{margin-top:10px;color:var(--muted)}label{display:inline-flex;gap:7px;align-items:center;color:var(--muted)}input[type=checkbox]{accent-color:var(--accent)}@media(max-width:1000px){.cards{grid-template-columns:repeat(2,minmax(0,1fr))}.split{grid-template-columns:1fr}}@media(max-width:640px){.wrap{padding:14px}.top{display:block}.cards{grid-template-columns:1fr}.kv{grid-template-columns:1fr}.actions{align-items:stretch}.actions>*{width:100%;justify-content:center}}
</style></head><body><div class="wrap"><div class="top"><div class="title"><h1>Screentra Cast Player Admin</h1><p>Easy setup / diagnostics for this local signage player. No layout editor here.</p></div><div id="overall" class="pill warn">LOADING</div></div>
<div class="cards"><section class="metric"><div class="label">CPU</div><div id="cpuValue" class="value">—</div><div id="cpuSub" class="sub">Temp —</div><div class="bar"><div id="cpuBar" class="fill"></div></div></section><section class="metric"><div class="label">RAM</div><div id="ramValue" class="value">—</div><div id="ramSub" class="sub">—</div><div class="bar"><div id="ramBar" class="fill"></div></div></section><section class="metric"><div class="label">GPU</div><div id="gpuValue" class="value">—</div><div id="gpuSub" class="sub">—</div><div class="bar"><div id="gpuBar" class="fill"></div></div></section></div>
<div class="sections">
<div class="split fixed-panels"><section class="panelcard"><h2>Device online / working</h2><div id="device" class="kv"></div><div class="actions"><button onclick="refreshAll()">Refresh</button><a class="btn" href="/">Open player</a><a class="btn" href="/touch-calibration.html">Touch calibration</a></div><div id="deviceMsg" class="statusline"></div></section><section class="panelcard"><h2>Services</h2><div id="services"></div><div class="actions"><button onclick="restartCore()">Restart heartbeat + actor</button><button class="danger" onclick="rebootDevice()">Reboot device</button></div></section></div>
<details class="section"><summary><span>Backup</span><span class="chev">›</span></summary><div class="body"><div class="kv"><div class="k">Client software backup</div><div class="v">Creates a portable software/config-shape archive for this player. It excludes client identity, server URL, config.json, CA/certs/keys, cached layouts, admin sessions, Chromium profiles, and previous backups.</div><div class="k">Update recommendation</div><div class="v">For client software updates, use the server-served installer/update_client path unless the client cannot reach the server. A separate upload-style update file would need package signing, CA preservation, rollback, and offline restore rules.</div></div><div class="actions"><button onclick="backupClient()">Create client backup</button></div><div id="backupMsg" class="statusline"></div></div></details>
<details class="section"><summary><span>Certificate / CA</span><span class="chev">›</span></summary><div class="body"><div id="ca" class="kv"></div><div class="actions"><button onclick="refreshCa()">Refresh CA from server</button><button onclick="loadCerts()">Re-check cert</button></div><div id="caMsg" class="statusline"></div></div></details>
<details class="section"><summary><span>Displays / touch</span><span class="chev">›</span></summary><div class="body"><div class="split"><div><h3>Displays</h3><div id="displays" class="kv"></div><div class="actions"><label>Active displays <select id="displayCount"><option value="1">1</option><option value="2">2</option><option value="3">3</option><option value="4">4</option></select></label><button onclick="saveDisplayCount()">Apply display count</button></div></div><div><h3>Touch binding</h3><div id="touchSummary" class="kv"></div><div class="actions"><label>Touch device <select id="touchDevice"></select></label><label>Bind to display <select id="touchDisplayA"></select></label><label><input id="touchJoined" type="checkbox" onchange="toggleTouchJoined()"> allow joined/tiled two-display touch surface</label><label id="touchDisplayBWrap" style="display:none">Second display <select id="touchDisplayB"></select></label><button onclick="saveTouchBinding()">Apply touch binding</button></div></div></div><div id="displayMsg" class="statusline"></div></div></details>
<details class="section"><summary><span>Logs</span><span class="chev">›</span></summary><div class="body"><div class="logbar"><select id="logTarget"><option value="heartbeat">heartbeat</option><option value="actor">actor</option><option value="renderer0">renderer0</option><option value="kiosk0">labwc kiosk</option><option value="launcher">launcher</option><option value="touch">touch</option><option value="install">install</option><option value="heartbeat-cache">heartbeat cache</option><option value="all">all</option></select><button onclick="loadLogs()">Load logs</button></div><pre id="logs">Select a log target.</pre></div></details>
</div></div><script>
const $=id=>document.getElementById(id); const esc=s=>String(s??'').replace(/[&<>\"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','\"':'&quot;',"'":'&#39;'}[c]));
function kv(keys){return keys.map(([k,v])=>`<div class="k">${esc(k)}</div><div class="v">${esc(v??'—')}</div>`).join('')} function pill(ok,txt,cls){return `<span class="pill ${cls|| (ok?'ok':'err')}">${esc(txt)}</span>`} function servicePill(x){const active=String(x.active||'unknown').toLowerCase(); const enabled=String(x.enabled||'').toLowerCase(); if(active==='ready')return pill(true,'READY','ready'); if(active==='disabled'||enabled==='disabled')return pill(true,'DISABLED','disabled'); return pill(!!x.active_ok,x.active||'unknown');}
function pct(v){v=Number(v); return Number.isFinite(v)?Math.max(0,Math.min(100,v)):0} function fmtPct(v){return Number.isFinite(Number(v))?Number(v).toFixed(1)+'%':'—'} function bytes(n){n=Number(n); if(!Number.isFinite(n)||n<=0)return '—'; const u=['B','KB','MB','GB','TB']; let i=0; while(n>=1024&&i<u.length-1){n/=1024;i++} return n.toFixed(i?1:0)+' '+u[i]}
async function readTextBounded(response,maximum){const reader=response.body&&response.body.getReader?response.body.getReader():null;if(!reader)throw new Error('response body is unavailable');const decoder=new TextDecoder();let total=0,text='';try{while(true){const part=await reader.read();if(part.done){text+=decoder.decode();return text;}const value=part.value||new Uint8Array();total+=value.byteLength;if(total>maximum){try{await reader.cancel();}catch(_e){}throw new Error('response exceeds its size limit');}text+=decoder.decode(value,{stream:true});}}finally{reader.releaseLock();}}
async function api(path,opts){const r=await fetch(path,{cache:'no-store',...(opts||{})}); const t=await readTextBounded(r,64*1024); try{return JSON.parse(t)}catch{return {raw:t,status:r.status}}}
async function refreshAll(){const d=await api('/api/admin/status'); renderStatus(d)}
function renderCards(d){const m=d.metrics||{}, cpu=m.cpu||{}, ram=m.ram||{}, gpu=m.gpu||{}, s=d.status||{}; $('cpuValue').textContent=fmtPct(cpu.percent); $('cpuSub').textContent='Temp '+(cpu.temp_c!=null?cpu.temp_c+' °C':'—')+(cpu.loadavg?` · load ${Number(cpu.loadavg[0]).toFixed(2)}`:''); $('cpuBar').style.width=pct(cpu.percent)+'%'; $('ramValue').textContent=fmtPct(ram.percent); $('ramSub').textContent=`${bytes(ram.used_bytes)} / ${bytes(ram.total_bytes)}`; $('ramBar').style.width=pct(ram.percent)+'%'; $('gpuValue').textContent=gpu.percent!=null?fmtPct(gpu.percent):(gpu.temp_c!=null?gpu.temp_c+' °C':'—'); const gpuNotes=(gpu.health_notes||[]).join(' · '); $('gpuSub').textContent=(gpu.device||gpu.vendor||'GPU')+(gpu.health?` · ${gpu.health}`:'')+(gpu.percent==null?' · usage n/a':'')+(gpu.frequency_mhz!=null?` · ${gpu.frequency_mhz} MHz`:'')+(gpu.vram_percent!=null?` · VRAM ${fmtPct(gpu.vram_percent)}`:'')+(gpuNotes?` · ${gpuNotes}`:''); $('gpuBar').style.width=pct(gpu.percent)+'%';}
function renderStatus(d){const s=d.status||{}; $('overall').className='pill '+(s.connection==='online'?'ok':'err'); $('overall').textContent=s.connection==='online'?'ONLINE':'CHECK'; renderCards(d); $('device').innerHTML=kv([['Hostname',s.hostname],['LAN admin URL',s.admin_url],['Client ID',s.client_id],['Server',s.server_url],['Connection',s.connection],['Last seen',s.last_seen],['Display',`${s.display_label||'—'} · ${s.display_resolution||'—'} · idx ${s.display_index}`],['Layout',s.assigned_layout_id||'No layout assigned'],['Touch',s.touch_device||'not detected']]); const ca=d.ca||{}; $('ca').innerHTML=kv([['CA path',ca.ca_path],['CA SHA256',ca.ca_sha256],['Published CA',ca.published_ca_url],['Verify',ca.verify?.ok?'OK':(ca.verify?.error||'failed')],['Server cert expires',ca.verify?.not_after]]); $('services').innerHTML=(d.services||[]).map(x=>`<div class="service"><div><b>${esc(x.name)}</b><div class="small">enabled: ${esc(x.enabled)}${x.note?' · '+esc(x.note):''}</div></div>${servicePill(x)}</div>`).join(''); const g=d.display_governance||{}; const dc=$('displayCount'); if(dc) dc.value=String(g.active_max_displays||1); renderTouchControls(d); const tb=d.touch?.binding||{}; $('displays').innerHTML=kv([['Active display count',`${g.active_max_displays||1} / detected ${g.installer_detected_max_displays||1}`],['Outputs',(d.outputs||[]).map(o=>`${o.name}:${o.enabled===true?'on':(o.enabled===false?'off':'connected')} ${o.current_mode?(o.current_mode.width?o.current_mode.width+'x'+o.current_mode.height:(o.current_mode.label||'')):''}`).join(' | ')||'—'],['Calibration runs',(d.touch?.calibration||[]).length]]); $('touchSummary').innerHTML=kv([['Touch devices',(d.touch?.devices||[]).map(t=>`${t.name} ${t.path} ${t.reason||''}`).join(' | ')||'—'],['Touch binding',tb.device_name?`${tb.device_name} → ${(tb.target_connectors||tb.target_display_indexes||[]).join(', ')||'all active outputs'}${tb.allow_joined_displays?' (joined/tiled span)':''}`:'not set']]);}
async function loadCerts(){const c=await api('/api/admin/certificates'); $('ca').innerHTML=kv([['CA path',c.ca_path],['CA SHA256',c.ca_sha256],['Published CA',c.published_ca_url],['Verify',c.verify?.ok?'OK':(c.verify?.error||'failed')],['Server cert expires',c.verify?.not_after]]);}
async function refreshCa(){if(!confirm('Refresh the local CA from the saved server URL and restart heartbeat/actor?')) return; $('caMsg').textContent='Refreshing CA…'; const r=await api('/api/admin/ca/refresh',{method:'POST'}); $('caMsg').textContent=r.ok?'CA refreshed and services restarted.':('CA refresh failed: '+(r.error||JSON.stringify(r))); await loadCerts();}
async function restartCore(){if(!confirm('Restart heartbeat and actor services?'))return; const r=await api('/api/admin/services/restart',{method:'POST'}); alert(r.ok?'Restart requested.':'Restart failed: '+(r.error||JSON.stringify(r))); await refreshAll();}
async function rebootDevice(){if(!confirm('Reboot this player device now? The screen will go offline while it restarts.'))return; if(!confirm('Final confirmation: reboot the device?'))return; const msg=$('deviceMsg'); if(msg) msg.textContent='Scheduling reboot…'; const r=await api('/api/admin/device/reboot',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({confirm:true})}); if(msg) msg.textContent=r.ok?'Reboot scheduled. The admin page will disconnect shortly.':('Reboot failed: '+(r.error||JSON.stringify(r))); if(!r.ok) alert('Reboot failed: '+(r.error||JSON.stringify(r)));}
function renderTouchControls(d){const devSel=$('touchDevice'), a=$('touchDisplayA'), b=$('touchDisplayB'), joined=$('touchJoined'); if(!devSel||!a||!b||!joined)return; const tb=d.touch?.binding||{}; devSel.innerHTML=(d.touch?.devices||[]).map(t=>`<option value="${esc(t.path)}" data-name="${esc(t.name)}" ${t.path===tb.device_path?'selected':''}>${esc(t.name)} · ${esc(t.path)}</option>`).join('') || '<option value="">No touch device detected</option>'; const outs=(d.outputs||[]); const opts=outs.map((o,i)=>`<option value="${i}">${esc(o.name||('display '+i))}</option>`).join('') || '<option value="0">display 0</option>'; a.innerHTML=opts; b.innerHTML=opts; const idxs=tb.target_display_indexes||[0]; a.value=String(idxs[0]??0); b.value=String(idxs[1]??1); joined.checked=!!tb.allow_joined_displays; toggleTouchJoined();}
function toggleTouchJoined(){const wrap=$('touchDisplayBWrap'); if(wrap) wrap.style.display=$('touchJoined')?.checked?'inline-flex':'none';}
async function saveTouchBinding(){const dev=$('touchDevice'); const joined=!!$('touchJoined')?.checked; const idxs=[Number($('touchDisplayA')?.value||0)]; if(joined) idxs.push(Number($('touchDisplayB')?.value||1)); if(joined&&idxs[0]===idxs[1]){alert('Choose two different displays for joined/tiled touch mode.');return;} if(joined&&!confirm('Joined/tiled mode maps this touchscreen across the active desktop for two-display Surface/NVIDIA-style systems. Continue?'))return; const payload={device_path:dev?.value||null,device_name:dev?.selectedOptions?.[0]?.dataset?.name||null,target_display_indexes:idxs,allow_joined_displays:joined}; const msg=$('displayMsg'); if(msg) msg.textContent='Applying touch binding…'; const r=await api('/api/admin/touch-binding',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(payload)}); if(msg) msg.textContent=r.ok?'Touch binding applied; labwc/kiosk services are restarting.':('Failed: '+(r.error||JSON.stringify(r))); setTimeout(refreshAll,4000);}
async function saveDisplayCount(){const v=Number($('displayCount').value||1); if(v>1&&!confirm('Enable '+v+' active displays? Touch coordinates may change until outputs settle.'))return; const msg=$('displayMsg'); if(msg) msg.textContent='Applying display count…'; const r=await api('/api/admin/display-count',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({max_displays:v})}); if(msg) msg.textContent=r.ok?'Display count applied; kiosk services are restarting.':('Failed: '+(r.error||JSON.stringify(r))); setTimeout(refreshAll,2500);}
async function backupClient(){if(!confirm('Create a client software backup archive? This excludes client identity, server URL, CA/certs, cached layouts, auth sessions, Chromium profiles, and previous backups.'))return; const msg=$('backupMsg'); if(msg) msg.textContent='Creating backup…'; const r=await api('/api/admin/client-backup',{method:'POST'}); if(r.ok){if(msg) msg.innerHTML='Backup created: <a class="btn" href="'+esc(r.download_url)+'">Download '+esc(r.filename)+'</a> · '+bytes(r.bytes);} else {if(msg) msg.textContent='Backup failed: '+(r.error||JSON.stringify(r));}}
async function loadLogs(){const target=$('logTarget').value; $('logs').textContent='Loading…'; const r=await api('/api/admin/logs?target='+encodeURIComponent(target)); $('logs').textContent=r.text || (r.logs?Object.entries(r.logs).map(([k,v])=>'## '+k+'\\n'+v).join('\\n\\n') : JSON.stringify(r,null,2));}
refreshAll(); setInterval(refreshAll, 8000);
</script></body></html>"""
from urllib.parse import unquote

PLAYER_HTML = r'''<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Screentra Cast Cached Player</title>
<style>
*{box-sizing:border-box}@font-face{font-family:'Berkshire Swash';font-style:normal;font-weight:400;font-display:swap;src:url('/assets/fonts/berkshire-swash-400.woff2') format('woff2')}@font-face{font-family:'Butcherman';font-style:normal;font-weight:400;font-display:swap;src:url('/assets/fonts/butcherman-400.woff2') format('woff2')}@font-face{font-family:'Creepster';font-style:normal;font-weight:400;font-display:swap;src:url('/assets/fonts/creepster-400.woff2') format('woff2')}@font-face{font-family:'Nosifer';font-style:normal;font-weight:400;font-display:swap;src:url('/assets/fonts/nosifer-400.woff2') format('woff2')}@font-face{font-family:'Festive';font-style:normal;font-weight:400;font-display:swap;src:url('/assets/fonts/festive-400.woff2') format('woff2')}@font-face{font-family:'Pinyon Script';font-style:normal;font-weight:400;font-display:swap;src:url('/assets/fonts/pinyon-script-400.woff2') format('woff2')}@font-face{font-family:'Mountains of Christmas';font-style:normal;font-weight:400;font-display:swap;src:url('/assets/fonts/mountains-of-christmas-400.woff2') format('woff2')}@font-face{font-family:'Mountains of Christmas';font-style:normal;font-weight:700;font-display:swap;src:url('/assets/fonts/mountains-of-christmas-700.woff2') format('woff2')} html,body,#player{margin:0;width:100vw;height:100vh;background:#000;overflow:hidden;color:#fff;font-family:system-ui,-apple-system,Segoe UI,sans-serif;cursor:none;container-type:size}.widget{position:absolute;overflow:hidden;cursor:none} iframe{background:#000;cursor:none}.fallback{display:grid;place-items:center;height:100vh;text-align:center;color:#94a3b8}.fallback strong{display:block;color:#e2e8f0;font-size:2rem;margin-bottom:.5rem}.clock,.date{display:flex;align-items:center;justify-content:center;width:100%;height:100%}iframe{background:#000;cursor:none}.was-link{display:inline-flex;align-items:center;gap:.45em;border:1px dashed rgba(125,211,252,.65);background:rgba(14,116,144,.16);color:#bae6fd;border-radius:999px;padding:.14em .55em;text-decoration:none}.was-link:after{content:'was link';font-size:.68em;letter-spacing:.08em;text-transform:uppercase;color:#7dd3fc}
</style>
</head>
<body><div id="player"><div class="fallback"><div><strong>Waiting for assigned layout</strong><span>Heartbeat will cache a layout when assigned.</span></div></div></div>
<script src="/assets/runtime/player-embed.js"></script>
<script>
const cachedServerUrl=__SCREENTRA_SERVER_URL__;
const cachedClientId=(typeof __SCREENTRA_CLIENT_ID__!=='undefined'?__SCREENTRA_CLIENT_ID__:'');
const CACHED_INTERACTIVE_TYPES={button:1,dropdown:1,radio:1,checkbox:1,'checkbox-list':1,textbox:1,keyboard:1};
function cachedRuntime(){const r=typeof window!=='undefined'?window.RipleyPreviewRenderer:null;return r&&typeof r.buildWidgetHTML==='function'?r:null;}
let currentHash='';
async function readTextBounded(response,maximum){const reader=response.body&&response.body.getReader?response.body.getReader():null;if(!reader)throw new Error('response body is unavailable');const decoder=new TextDecoder();let total=0,text='';try{while(true){const part=await reader.read();if(part.done){text+=decoder.decode();return text;}const value=part.value||new Uint8Array();total+=value.byteLength;if(total>maximum){try{await reader.cancel();}catch(_e){}throw new Error('response exceeds its size limit');}text+=decoder.decode(value,{stream:true});}}finally{reader.releaseLock();}}
function esc(s){return String(s??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));}
function normWidgetType(w){return (w.widget_type || w.type || '').toLowerCase().replace(/_/g,'-');}
function props(w){return w.props || w.properties || {};}
const cachedMediaIndex=(typeof __SCREENTRA_MEDIA_INDEX__==='undefined'||!__SCREENTRA_MEDIA_INDEX__)?{}:__SCREENTRA_MEDIA_INDEX__;
function cachedAssetUrl(u){const value=String(u||'');const sha=cachedMediaIndex[value]||(value.startsWith('/media/by-hash/')?value.slice(15):'');if(sha&&/^[0-9a-f]{64}$/.test(sha))return '/media-cache/'+sha;return value.startsWith('/uploads/')&&cachedServerUrl?cachedServerUrl+value:value;}
function isYouTubeUrl(u){return /(?:youtube\.com|youtu\.be)/i.test(String(u||''));}
function youtubeId(u){const s=String(u||'');let m=s.match(/[?&]v=([^&]+)/); if(m) return m[1]; m=s.match(/youtu\.be\/([^?&/]+)/); if(m) return m[1]; m=s.match(/youtube\.com\/(?:embed|shorts)\/([^?&/]+)/); return m?m[1]:'';}
function youtubeEmbedUrl(u,p){const id=youtubeId(u); const params=new URLSearchParams({autoplay:'1',mute:(p.mute||p.muted)?'1':'0',loop:'1',playsinline:'1',rel:'0'}); if(id) params.set('playlist',id); return id ? ('https://www.youtube.com/embed/'+encodeURIComponent(id)+'?'+params.toString()) : String(u||'');}
function cachedOpacity(value){const n=Number(value);return (Number.isFinite(n)?Math.max(0,Math.min(100,n))/100:1);}
function styleFor(w){const rx=Number(w.x)||0,ry=Number(w.y)||0,rw=Number(w.w??w.width)||0.1,rh=Number(w.h??w.height)||0.1,/* shared geometry rule: fractions iff all finite values are in [0,1] */percentMode=![rx,ry,rw,rh].every(v=>Number.isFinite(v)&&v>=0&&v<=1),x=percentMode?rx/100:rx,y=percentMode?ry/100:ry,ww=percentMode?rw/100:rw,hh=percentMode?rh/100:rh,z=Number(w.z)||1;return `left:${x*100}%;top:${y*100}%;width:${ww*100}%;height:${hh*100}%;z-index:${z};`;}
function wmoIcon(code){const m={'0':'☀️','1':'🌤️','2':'⛅','3':'☁️','45':'🌫️','48':'🌫️','51':'🌦️','53':'🌦️','55':'🌦️','61':'🌧️','63':'🌧️','65':'🌧️','71':'❄️','73':'❄️','75':'❄️','80':'🌦️','81':'🌧️','82':'🌧️','95':'⛈️','96':'⛈️','99':'⛈️'};return m[String(code)]||'🌤️';}
function wmoIconHtml(code,p,staticOnly=false){const key=String(code),custom=p&&p.custom_icons&&p.custom_icons[key];if(custom)return `<img src="${esc(custom)}" style="width:100%;height:100%;object-fit:contain;">`;const slugs={'0':'clear-day','1':'mostly-clear-day','2':'partly-cloudy-day','3':'overcast-day','45':'fog-day','48':'overcast-day-fog','51':'drizzle','53':'drizzle','55':'extreme-drizzle','61':'rain','63':'rain','65':'extreme-rain','71':'snow','73':'snow','75':'extreme-snow','80':'partly-cloudy-day-rain','81':'overcast-day-rain','82':'extreme-day-rain','95':'thunderstorms-day','96':'thunderstorms-day-hail','99':'extreme-thunderstorms-day','0_night':'clear-night','1_night':'mostly-clear-night','2_night':'partly-cloudy-night','3_night':'overcast-night','45_night':'fog-night','48_night':'overcast-night-fog','80_night':'partly-cloudy-night-rain','81_night':'overcast-night-rain','82_night':'extreme-night-rain','95_night':'thunderstorms-night','96_night':'thunderstorms-night-hail','99_night':'extreme-thunderstorms-night-hail'},slug=slugs[key]||'partly-cloudy-day',prefix=staticOnly?'/assets/weather/meteocons/fill-static/':'/assets/weather/meteocons/fill/';return `<img class="ripley-weather-icon" src="${prefix}${slug}.svg?v=20261030100000-weather-animation-budget" alt="Weather" loading="eager" decoding="async" style="display:block;width:100%;height:100%;object-fit:contain;">`;}
function weatherAlertMarkup(slug,label){return '<img class="ripley-weather-alert-icon" src="/assets/weather/meteocons/fill-static/'+slug+'.svg" alt="'+esc(label)+'" loading="eager" decoding="async" style="display:block;width:100%;height:100%;object-fit:contain;">';}
function weatherAlertColorCodeHtml(alerts){const items=Array.isArray(alerts)?alerts.filter(Boolean).map(String):(alerts?[String(alerts)]:[]);if(!items.length)return '';const label=items.join(', '),lower=label.toLowerCase(),slug=/warning/.test(lower)?'code-red':/watch/.test(lower)?'code-orange':/advisory|statement|outlook/.test(lower)?'code-yellow':'code-purple';return weatherAlertMarkup(slug,label);}
function weatherAlertConditionHtml(alerts){const items=Array.isArray(alerts)?alerts.filter(Boolean).map(String):(alerts?[String(alerts)]:[]);if(!items.length)return '';const label=items.join(', '),lower=label.toLowerCase();let slug=null;if(/flood/.test(lower))slug='extreme-rain';else if(/fog|low visibility/.test(lower))slug='fog-day';else if(/thunder|lightning|severe/.test(lower))slug='extreme-thunderstorms-day';else if(/snow|blizzard|winter|ice|freez/.test(lower)&&!/squall/.test(lower))slug='extreme-snow';return slug?weatherAlertMarkup(slug,label):'';}
function weatherFor(p,i){const d=p._weather_data||{},q=d.daily||{},codes=q.weather_code_day||q.weather_code||q.weathercode||[],code=codes[i]??d.current_weather?.weather_code??d.current_weather?.weathercode??2,winds=q.wind_speed||q.windspeed||[],windRaw=winds[i]??d.current_weather?.windspeed??0,alertSeries=q.weather_alerts||q.weather_alert||[],alertValue=alertSeries[i],alerts=Array.isArray(alertValue)?alertValue.filter(Boolean).map(String):(alertValue?[String(alertValue)]:[]),metric=String(p.unit||(p.units==='metric'?'C':'F')).toUpperCase()!=='F',sourceF=d.source==='noaa_nws',display=v=>{if(v==null||Number.isNaN(Number(v)))return '';const n=Number(v);return Math.round(sourceF?(metric?(n-32)*5/9:n):(metric?n:n*9/5+32));},highRaw=q.temperature_2m_max?.[i]??d.current_weather?.temperature,lowRaw=q.temperature_2m_min?.[i]??highRaw,currentRaw=d.current_weather?.temperature??highRaw,descriptions={'0':'Clear','1':'Mainly clear','2':'Partly cloudy','3':'Overcast','45':'Fog','48':'Rime fog','51':'Light drizzle','53':'Moderate drizzle','55':'Dense drizzle','61':'Slight rain','63':'Moderate rain','65':'Heavy rain','71':'Slight snow','73':'Moderate snow','75':'Heavy snow','80':'Rain showers','81':'Heavy rain showers','82':'Violent rain showers','95':'Thunderstorm','96':'Thunderstorm with hail','99':'Severe thunderstorm'};return {code,icon:wmoIcon(code),current:display(currentRaw),high:display(highRaw),low:display(lowRaw),alerts:alerts,alerts_text:alerts.join(' / '),desc:d.source==='unavailable'?'':(descriptions[String(code)]||''),precip:q.precipitation_probability_max?.[i]??0,wind:Math.round(Number(windRaw||0)*(metric?1.60934:1)),unit:metric?'°C':'°F',windUnit:metric?'km/h':'mph'};}
function calendarOverrideMatches(event,override){const type=String(override&&(override.match_type||override.match)||(override&&override.uid?'uid':'title')).toLowerCase(),value=String(override&&(override.match_value||override.value||(type==='uid'?override.uid:override.title))||'').trim();if(!value)return false;if(override.source_date&&String(override.source_date)!==String(event.source_date||''))return false;if(type==='uid')return String(event.uid||'').trim()===value;return String(event.summary||'').trim().toLocaleLowerCase()===value.toLocaleLowerCase();}function applyCalendarOverrides(events,overrides,timeFormat){const list=Array.isArray(overrides)?overrides:[];return(Array.isArray(events)?events:[]).map(event=>{const o=list.find(item=>calendarOverrideMatches(event,item));if(!o)return event;const date=/^\d{4}-\d{2}-\d{2}$/.test(String(o.date||''))?String(o.date):event.date,corrected=String(o.time||''),match=corrected.match(/^(\d{1,2}):(\d{2})$/);let time=event.time;if(match){const hour=Number(match[1]),minute=Number(match[2]);if(hour>=0&&hour<=23&&minute>=0&&minute<=59)time=timeFormat==='24'?String(hour).padStart(2,'0')+':'+String(minute).padStart(2,'0'):(hour%12||12)+':'+String(minute).padStart(2,'0')+' '+(hour>=12?'PM':'AM');}return Object.assign({},event,{date,time,sort_time:match?Number(match[1])*60+Number(match[2]):event.sort_time,override_applied:true});});}function parseCalendarText(raw,maxEvents,timeFormat,overrides){const unfolded=String(raw||'').replace(/\r?\n[ \t]/g,''),out=[];const blocks=unfolded.match(/BEGIN:VEVENT[\s\S]*?END:VEVENT/g)||[];blocks.forEach(block=>{const start=(block.match(/(?:^|\n)DTSTART(?:;[^:]+)?:([^\n]+)/)||[])[1],uid=((block.match(/(?:^|\n)UID:(.*)/)||[])[1]||'').trim(),summary=((block.match(/(?:^|\n)SUMMARY:(.*)/)||[])[1]||'').trim(),location=((block.match(/(?:^|\n)LOCATION:(.*)/)||[])[1]||'').trim();if(!start||!summary)return;const date=start.match(/^(\d{4})(\d{2})(\d{2})/);if(!date)return;const hh=(start.match(/T(\d{2})(\d{2})/)||[])[1],mm=(start.match(/T\d{2}(\d{2})/)||[])[1];let time='All day';if(hh!=null){const n=Number(hh);time=timeFormat==='24'?String(n).padStart(2,'0')+':'+(mm||'00'):(n%12||12)+':'+(mm||'00')+' '+(n>=12?'PM':'AM');}out.push({uid,summary,location,time,date:date[1]+'-'+date[2]+'-'+date[3],source_date:date[1]+'-'+date[2]+'-'+date[3],source_start:start,sort_time:hh==null?0:Number(hh)*60+Number(mm||'0')});});const today=new Date().toISOString().slice(0,10);return applyCalendarOverrides(out,overrides,timeFormat).filter(e=>e.date>=today).sort((a,b)=>a.date.localeCompare(b.date)||(Number(a.sort_time)||0)-(Number(b.sort_time)||0)||a.summary.localeCompare(b.summary)).slice(0,Math.max(1,Math.min(30,Number(maxEvents)||7)));}
function calendarFor(p,i){return Array.isArray(p._calendar_events)?p._calendar_events[i]||null:null;}
async function loadCalendar(p,layoutId,widgetId){if(!layoutId||!widgetId)return;const url='/api/ics-proxy?layout_id='+encodeURIComponent(layoutId)+'&widget_id='+encodeURIComponent(widgetId);for(let attempt=0;attempt<3;attempt++){try{const r=await fetch(url,{cache:'no-store'});if(!r.ok){if([429,502,503,504].includes(r.status)&&attempt<2){await new Promise(resolve=>setTimeout(resolve,3500));continue;}throw new Error('calendar '+r.status);}const t=await readTextBounded(r,4*1024*1024);p._calendar_events=parseCalendarText(t,p.max_events,p.time_format==='24'?'24':'12',p.calendar_time_overrides);return;}catch(_e){if(attempt<2){await new Promise(resolve=>setTimeout(resolve,3500));continue;}p._calendar_events=[];}}}
function repeatCount(p,e){const r=e.repeat||{},t=String(p._widget_type||p.widget_type||'').toLowerCase();if(r.group&&t==='traffic'){const available=cachedTrafficRelevantEvents(p,p.traffic_variable).length,requested=Math.max(1,Math.min(30,Number(p.max_events)||Number(r.count)||1));return p.hide_if_empty===true?Math.min(requested,available):requested;}if(r.group&&t==='calendar'){const requested=Math.max(1,Math.min(30,Number(p.max_events)||Number(r.count)||5)),es=Array.isArray(p.template_elements)?p.template_elements:[],hasCalendarExemplar=es.some(item=>{const q=item&&item.props||{},source=q.variable_source||(item&&item.type==='variable_icon'?'weather':'date');return source==='calendar'&&!(item.repeat&&item.repeat.group);});return hasCalendarExemplar?Math.max(1,requested-1):requested;}return r.group?Math.max(1,Math.min(14,Number(p.shown_days)||Number(r.count)||4)):Math.max(1,Number(r.count)||1);}
function repeatSizingCount(p,e){const actual=repeatCount(p,e),r=e.repeat||{};if(!r.group)return actual;const es=Array.isArray(p.template_elements)?p.template_elements:[],preserves=es.some(item=>{const q=item&&item.repeat||{};return q.group===r.group&&(q.preserve_size===true||q.preserve_size===1||/^(true|1|yes|on)$/i.test(String(q.preserve_size||'')));});if(!preserves)return actual;const t=String(p._widget_type||p.widget_type||p.type||'').toLowerCase();let requested;if(t==='traffic')requested=Number(p.max_events)||Number(r.count)||3;else if(t==='calendar')requested=Number(p.max_events)||Number(r.count)||5;else requested=Number(p.shown_days)||Number(r.count)||4;return Math.max(actual,Math.min(30,requested));}
function groupMetrics(es){const g={};es.forEach(e=>{const id=e.repeat&&e.repeat.group;if(!id)return;const r=e.repeat,x=Number(e.x)||0,y=Number(e.y)||0,w=Number(e.width)||120,h=Number(e.height)||80,m=g[id]||(g[id]={minX:x,minY:y,maxX:x+w,maxY:y+h,gapX:Number(r.gap_x)||0,gapY:Number(r.gap_y)||0,mode:r.mode||'rows'});m.minX=Math.min(m.minX,x);m.minY=Math.min(m.minY,y);m.maxX=Math.max(m.maxX,x+w);m.maxY=Math.max(m.maxY,y+h);});return g;}
function templateEl(e,p,i,g,dw,dh){const q=Object.assign({},e.props||{}),r=e.repeat||{},m=r.group&&g[r.group];if(i&&q.variable_source!=='calendar'){const n=Number(q.day_offset??q.weather_day_offset)||0;q.day_offset=n+i;q.weather_day_offset=n+i;}let x=Number(e.x)||0,y=Number(e.y)||0,w=Number(e.width)||120,h=Number(e.height)||80;if(m){const mode=m.mode||r.mode||'rows',order=String(r.order||'').toLowerCase().replace(/_/g,'-');if(mode==='columns'){if(i)x+=i*(m.maxX-m.minX+m.gapX);}else if(order==='bottom-up'){const sizing=repeatSizingCount(p,e),rowStep=(m.maxY-m.minY)+m.gapY,requiredHeight=m.maxY+Math.max(0,sizing-1)*rowStep,canvasHeight=Math.max(Number(p.template_height)||0,requiredHeight);y=canvasHeight-(m.maxY-m.minY)+y-m.minY-i*rowStep;}else if(i)y+=i*(m.maxY-m.minY+m.gapY);}const a=q.align||'center',j=a==='left'?'flex-start':a==='right'?'flex-end':'center';let st=`position:absolute;box-sizing:border-box;left:${x/dw*100}%;top:${y/dh*100}%;width:${w/dw*100}%;height:${h/dh*100}%;display:flex;align-items:center;justify-content:${j};text-align:${a};overflow:hidden;z-index:${Number(e.z)||0};color:${q.color||'#fff'};font-family:${cachedFontFamily(q)};font-size:clamp(4px,min(calc(${(Number(q.font_size)||24)/dw*100}cqw),calc(${(Number(q.font_size)||24)/dh*100}cqh)),${(Number(q.font_size)||24)*4}px);font-weight:${['variable_icon','variable_text','variable','date'].includes(e.type)?800:(q.font_weight||700)};line-height:1.08;`;let inner='';if(e.type==='rectangle')st+=`background:${q.color||'#1e293b'};opacity:${cachedOpacity(q.opacity)};border-radius:${cachedCornerRadiusCss(q)};`;else if(e.type==='text')inner=esc(q.content||q.text||'Text');else if(e.type==='image'){const fit=['cover','contain','fill','none','scale-down'].includes(q.fit)?q.fit:'contain',radius=Number(q.radius)||0;inner=`<img src="${esc(cachedAssetUrl(q.url||q.src||''))}" style="display:block;width:100%;height:100%;object-fit:${fit};border-radius:${radius}px;">`;}else if(['variable_icon','variable_text','variable','date'].includes(e.type)){const k=q.variable_key||'';if(q.variable_source==='calendar'){const base=Number(q.calendar_event_index??(r.group?0:(q.day_offset??q.weather_day_offset)))||0,idx=Math.max(0,Math.min(29,base+(r.group?i+1:0))),ev=calendarFor(p,idx);if(k==='calendar_event_title')inner=esc(ev?.summary||'');else if(k==='calendar_event_time')inner=esc(ev?.time||'');else if(k==='calendar_event_location')inner=esc(ev?.location||'');else if(k==='calendar_event_date'){const d=ev?new Date(ev.date+'T00:00:00'):null;inner=esc(d&&!isNaN(d)?d.toLocaleDateString(undefined,{month:'short',day:'numeric',year:'numeric'}):'');}}else {const source=q.variable_source||(e.type==='variable_icon'?'weather':'date');if(source==='weather'){const wx=weatherFor(p,Math.max(0,Math.min(6,Number(q.day_offset??q.weather_day_offset)||0))),alertDay=Math.max(0,Math.min(6,Number(q.day_offset??q.weather_day_offset)||0))===0;if(k==='weather_icon'&&q.weather_icon_alerts&&alertDay&&wx.alerts.length)inner=weatherAlertConditionHtml(wx.alerts);else if(k==='weather-alert-code'&&(e.type==='variable_icon'||q.display_mode==='weather_icon'))inner=weatherAlertColorCodeHtml(wx.alerts);else if((k==='weather_alerts'||k==='weather-alerts')&&(e.type==='variable_icon'||q.display_mode==='weather_icon'))inner=weatherAlertConditionHtml(wx.alerts);else if(k==='weather_icon'||e.type==='variable_icon'||q.display_mode==='weather_icon')inner=wmoIconHtml(wx.code,p,false);else if(k==='current_temp')inner=esc(wx.current===''?'':wx.current+wx.unit);else if(k==='high_temp')inner=esc(wx.high===''?'':'High '+wx.high+wx.unit);else if(k==='low_temp')inner=esc(wx.low===''?'':'Low '+wx.low+wx.unit);else if(k==='weather_description')inner=esc(wx.desc);else if(k==='weather_alerts'||k==='weather-alerts'||k==='weather-alert-code')inner=esc(wx.alerts_text);else if(k==='precip_chance')inner=esc(wx.precip+'%');else if(k==='wind_speed')inner=esc(wx.wind===''?'':'Wind '+wx.wind+' '+wx.windUnit);else inner=esc(q.default_text||q.label||k);}else if(source==='traffic'){inner=esc(cachedTrafficVariableText(p,k,i));}else if(source==='date'){const d=new Date();d.setDate(d.getDate()+(Number(q.day_offset??q.weather_day_offset)||0));if(k==='day_name')inner=esc(d.toLocaleDateString(undefined,{weekday:'long'}));else if(k==='date_number')inner=esc(String(d.getDate()));else if(k==='month_day')inner=esc(d.toLocaleDateString(undefined,{month:'short',day:'numeric'}));else inner=esc(d.toLocaleDateString(undefined,{weekday:'long',month:'short',day:'numeric'}));}else inner=esc(q.default_text||q.label||k);}}else inner=esc(q.label||e.type||'');return `<div style="${st}">${inner}</div>`;}
function templateHtml(w){const p=props(w),es=Array.isArray(p.template_elements)?p.template_elements:[];if(!es.length)return '';const g=groupMetrics(es);let dw=Number(p.template_width)||760,dh=Number(p.template_height)||427.5;es.forEach(e=>{dw=Math.max(dw,(Number(e.x)||0)+(Number(e.width)||120));dh=Math.max(dh,(Number(e.y)||0)+(Number(e.height)||80));});es.forEach(e=>{const r=e.repeat||{},m=r.group&&g[r.group],count=repeatSizingCount(p,e);if(!m||!r.group)return;const stepX=(m.maxX-m.minX)+m.gapX,stepY=(m.maxY-m.minY)+m.gapY;if((m.mode||r.mode||'rows')==='columns')dw=Math.max(dw,m.maxX+Math.max(0,count-1)*stepX);else dh=Math.max(dh,m.maxY+Math.max(0,count-1)*stepY);});return `<div style="position:relative;width:100%;height:100%;overflow:hidden;container-type:size;">${es.slice().sort((a,b)=>(Number(a.z)||0)-(Number(b.z)||0)).map(e=>Array.from({length:repeatCount(p,e)},(_,i)=>templateEl(e,p,i,g,dw,dh)).join('')).join('')}</div>`;}
async function loadWeather(p){const lat=Number(p.lat||0),lon=Number(p.lon||0);if(!lat||!lon)return;try{const r=await fetch(`/api/weather/forecast?lat=${encodeURIComponent(lat)}&lon=${encodeURIComponent(lon)}`,{cache:'no-store'});if(r.ok)p._weather_data=JSON.parse(await readTextBounded(r,4*1024*1024));}catch(_e){}}
async function loadTraffic(p,widgetId){const lat=Number(p.lat||0),lon=Number(p.lon||0);if(!lat||!lon){p._traffic_data={configured:false,available:false,events:[]};return;}try{const radius=Math.max(1,Math.min(100,Number(p.radius_miles)||25)),r=await fetch(`/api/traffic/events?lat=${encodeURIComponent(lat)}&lon=${encodeURIComponent(lon)}&radius_miles=${encodeURIComponent(radius)}`,{cache:'no-store'});if(!r.ok)throw new Error('traffic '+r.status);p._traffic_data=JSON.parse(await readTextBounded(r,4*1024*1024));if(typeof filterTrafficEvents==='function'&&p._traffic_data.configured!==false&&p._traffic_data.available!==false)p._traffic_data.events=filterTrafficEvents(p._traffic_data.events,p,widgetId);}catch(_e){p._traffic_data={configured:false,available:false,events:[],message:'Traffic provider unavailable'};}}
const TRAFFIC_CLOSURE_STATE_KEY='screentra-cast.traffic-closure-tracking.v1',TRAFFIC_DAY_MS=86400000;function trafficReadState(){try{const raw=window.localStorage&&window.localStorage.getItem(TRAFFIC_CLOSURE_STATE_KEY),parsed=raw?JSON.parse(raw):{};return parsed&&typeof parsed==='object'&&!Array.isArray(parsed)?parsed:{};}catch(_e){return {};}}function trafficWriteState(state){try{if(window.localStorage)window.localStorage.setItem(TRAFFIC_CLOSURE_STATE_KEY,JSON.stringify(state));}catch(_e){}}function trafficEventKey(e){const id=String(e&&e.id||'').trim();if(id)return 'id:'+id;const fields=[e&&e.category,e&&e.event_type,e&&e.road,e&&e.direction,e&&e.description,e&&e.latitude,e&&e.longitude].map(v=>String(v==null?'':v).trim().toLowerCase()),fallback=fields.join('|');return fallback.replace(/^\|+|\|+$/g,'')?'fallback:'+fallback:'';}function trafficIsClosure(e){const category=String(e&&e.category||'').trim().toLowerCase(),type=String(e&&e.event_type||'').trim().toLowerCase(),description=String(e&&e.description||'').trim().toLowerCase(),lane=String(e&&e.lane_status||'').trim().toLowerCase();return category==='closure'||type.includes('closure')||/\b(?:closed|closure|closing)\b/.test(description+' '+lane);}function filterTrafficEvents(events,props,widgetId){const list=Array.isArray(events)?events:[],o=props||{},scope=String(widgetId||o._traffic_widget_id||'traffic-widget'),state=trafficReadState(),manual=o.manual_closure_blocking===true,active={};list.forEach(e=>{if(!trafficIsClosure(e))return;const key=trafficEventKey(e);if(key)active[key]=true;});let records=Array.isArray(o.blocked_closures)?o.blocked_closures:[];if(manual){const pruned=records.filter(r=>{const key=String(r&&r.key||trafficEventKey(r)||'');return key&&active[key];});if(pruned.length!==records.length)o.blocked_closures=pruned;records=pruned;}const blocked={};if(manual)records.forEach(r=>{const key=String(r&&r.key||trafficEventKey(r)||'');if(key)blocked[key]=true;});if(o.hide_long_term_closures!==true){if(state[scope]){delete state[scope];trafficWriteState(state);}return list.filter(e=>!trafficIsClosure(e)||!blocked[trafficEventKey(e)]);}const days=Math.max(1,Math.min(3650,Number(o.long_term_closure_days)||5)),cutoff=days*TRAFFIC_DAY_MS,now=Date.now(),tracked=state[scope]&&typeof state[scope]==='object'?state[scope]:{},visible=[];list.forEach(e=>{if(!trafficIsClosure(e)){visible.push(e);return;}const key=trafficEventKey(e);if(!key){visible.push(e);return;}if(blocked[key])return;let first=Number(tracked[key]);if(!Number.isFinite(first)||first>now)first=now;tracked[key]=first;if(now-first<cutoff)visible.push(e);});Object.keys(tracked).forEach(key=>{if(!active[key])delete tracked[key];});state[scope]=tracked;trafficWriteState(state);return visible;}
function cachedTrafficEvents(p){const live=p&&p._traffic_data&&Array.isArray(p._traffic_data.events)?p._traffic_data.events:null;return live||[];}
function cachedTrafficKind(e){return String(e&&((e.category||e.type||e.incident_type)||'event')).toLowerCase();}
function cachedTrafficDescription(e){return String(e&&((e.description||e.headline||e.message)||''));}
function cachedTrafficRelevantEvents(p,key){const events=cachedTrafficEvents(p),k=key||'traffic_summary',terms=k==='traffic_incidents'?['crash','incident']:k==='traffic_closures'?['closure']:k==='traffic_delays'?['delay','congestion']:k==='traffic_crashes_closures'?['crash','closure']:null;return terms?events.filter(e=>terms.some(term=>cachedTrafficKind(e).includes(term))):events;}
function cachedTrafficVariableText(p,key,index){const events=cachedTrafficRelevantEvents(p,key),k=key||'traffic_summary';if(k==='traffic_crashes_closures'){const event=events[Math.min(Math.max(0,Number(index)||0),Math.max(0,events.length-1))];return String(event?cachedTrafficDescription(event):'');}return String(events.length)+' traffic event'+(events.length===1?'':'s');}
function cachedDateText(d,fmt){const months=['January','February','March','April','May','June','July','August','September','October','November','December'],days=['Sunday','Monday','Tuesday','Wednesday','Thursday','Friday','Saturday'],shortMonths=months.map(x=>x.slice(0,3)),shortDays=days.map(x=>x.slice(0,3)),tokens={YYYY:String(d.getFullYear()),YY:String(d.getFullYear()).slice(-2),MMMM:months[d.getMonth()],MMM:shortMonths[d.getMonth()],MM:String(d.getMonth()+1).padStart(2,'0'),M:String(d.getMonth()+1),dddd:days[d.getDay()],ddd:shortDays[d.getDay()],DD:String(d.getDate()).padStart(2,'0'),D:String(d.getDate())};return String(fmt||'dddd, MMMM D').replace(/YYYY|MMMM|dddd|MMM|ddd|MM|DD|YY|M|D/g,m=>tokens[m]);}
function cachedWeatherUpdatedNote(d){const meta=(d&&d.weather_meta)||{},off=d&&d.offline_cache;if(!(off&&off.cached)&&!meta.stale)return '';const at=new Date((off&&off.saved_at)||meta.last_updated||meta.fetched_at||'');const when=Number.isNaN(at.getTime())?'':at.toLocaleString([], {month:'short',day:'numeric',hour:'numeric',minute:'2-digit'});return `<div style="opacity:.65;font-size:.7em;margin-top:.6em;">Offline · last updated ${esc(when)}</div>`;}
function cachedOfflineNote(d){const off=d&&d.offline_cache;if(!(off&&off.cached))return '';const at=new Date(off.saved_at||'');const when=Number.isNaN(at.getTime())?'':at.toLocaleString([], {month:'short',day:'numeric',hour:'numeric',minute:'2-digit'});return `<div style="opacity:.65;font-size:.75em;margin-top:.6em;">Offline · last updated ${esc(when)}</div>`;}
function cachedClassicWeather(p){const d=p._weather_data,color=p.color||'#fff',ff=cachedFontFamily(p);if(!d||!d.daily){return `<div style="width:100%;height:100%;display:grid;place-items:center;color:${color};font-family:${ff};font-size:4rem;">${esc(p.location||'Weather')}</div>`;}const tpl=String(p.template||'3day'),n=tpl==='today'?1:(tpl==='5day'?6:(tpl==='7day'?7:4)),times=(d.daily.time||[]).slice(0,n),now=weatherFor(p,0),dayName=(t,i)=>{if(i===0)return 'Today';const dt=new Date(String(t)+'T12:00:00');return Number.isNaN(dt.getTime())?'':dt.toLocaleDateString([], {weekday:'short'});};const rows=times.map((t,i)=>{const w=weatherFor(p,i);return `<div style="display:flex;align-items:center;justify-content:space-between;background:rgba(255,255,255,.05);border-radius:.3em;padding:.5em .6em;"><span style="flex:1">${esc(dayName(t,i))}</span><span style="flex:1;text-align:center">${esc(w.icon)}</span><span style="flex:1;text-align:right"><strong>${esc(w.high)}${esc(w.unit)}</strong> <span style="opacity:.6">${esc(w.low)}${esc(w.unit)}</span></span></div>`;}).join('');return `<div style="width:100%;height:100%;box-sizing:border-box;padding:.4em;color:${color};font-family:${ff};font-size:2.6vh;display:flex;flex-direction:column;gap:.5em;"><div style="display:flex;justify-content:space-between;align-items:baseline;"><strong>${esc(p.location||'')}</strong><strong style="font-size:1.6em">${esc(now.current)}${esc(now.unit)}</strong></div>${rows}${cachedWeatherUpdatedNote(d)}</div>`;}
function cachedClockFormat(p){const raw=String((p&&p.format)||''),secs=!!(p&&(p.show_seconds===true||p.show_seconds==='true'));if(raw==='HH:mm'||raw==='HH:mm:ss'||raw==='hh:mm A'||raw==='hh:mm:ss A')return raw;if(raw==='12h')return secs?'hh:mm:ss A':'hh:mm A';return secs?'HH:mm:ss':'HH:mm';}
function cachedClockText(d,fmt){const h24=d.getHours(),h12=h24%12||12,minutes=String(d.getMinutes()).padStart(2,'0'),seconds=String(d.getSeconds()).padStart(2,'0'),ampm=h24>=12?'PM':'AM';return String(fmt||'HH:mm').replace(/HH|hh|ss|H|h|mm|m|s|A/g,m=>({HH:String(h24).padStart(2,'0'),hh:String(h12).padStart(2,'0'),ss:seconds,H:String(h24),h:String(h12),mm:minutes,m:String(d.getMinutes()),s:String(d.getSeconds()),A:ampm}[m]));}
function cachedFontFamily(p){const raw=String((p&& (p.font_family||p.fontFamily))||'').toLowerCase();if(raw.includes('berkshire swash'))return "'Berkshire Swash',sans-serif";if(raw.includes('butcherman'))return "'Butcherman',sans-serif";if(raw.includes('creepster'))return "'Creepster',sans-serif";if(raw.includes('nosifer'))return "'Nosifer',sans-serif";if(raw.includes('festive'))return "'Festive',sans-serif";if(raw.includes('pinyon script'))return "'Pinyon Script',sans-serif";if(raw.includes('mountains of christmas'))return "'Mountains of Christmas',sans-serif";const synced=(window.__SYNCED_FONT_FAMILIES||[]).find(f=>raw.split(',')[0].replace(/['"]/g,'').trim()===String(f).toLowerCase());if(synced)return "'"+synced+"',system-ui,sans-serif";return "system-ui,-apple-system,'Segoe UI',sans-serif";}
function cachedCornerRadiusCss(p){const base=Number(p&&p.radius!=null?p.radius:0)||0,get=k=>Number(p&&p[k]!=null?p[k]:base)||0;return get('radius_tl')+'px '+get('radius_tr')+'px '+get('radius_br')+'px '+get('radius_bl')+'px';}
function cachedCornerRadiusClipCss(p){return `inset(0 round ${cachedCornerRadiusCss(p)})`; }
function cachedDesignWidth(){const d=typeof document!=='undefined'&&document.documentElement&&document.documentElement.dataset;return d&&d.ripleyOrientation==='portrait'?540:960;}
function cachedResponsiveFontSize(value){const size=Math.max(1,Number(value)||1);return `clamp(6px,calc(${size/cachedDesignWidth()*100}cqw),${size*4}px)`;}
function countdownFontSize(p){return Math.max(8,Math.min(160,Number(p.font_size||p.fontSize||48)||48));}
function countdownText(node,now){const get=(name)=>node.getAttribute?node.getAttribute(name):(node.dataset||{})[name.slice(5).split('-').map((part,i)=>i?part[0].toUpperCase()+part.slice(1):part).join('')]||'',mode=get('data-countdown-mode')||'date',unit=get('data-countdown-duration-unit')||'minutes',value=Math.max(1,Number(get('data-countdown-duration-value'))||1),started=Number(get('data-countdown-started-at'))||now,target=mode==='duration'?started+value*({seconds:1000,minutes:60000,hours:3600000,days:86400000}[unit]||60000):new Date(get('data-countdown-target-date')||'').getTime(),diff=Math.max(0,target-now),expiry=get('data-countdown-expiry-text')||'Time\u2019s up!';if(!Number.isFinite(target)||target<=0)return get('data-countdown-invalid-text')||'Choose a date and time';if(diff<=0)return expiry;const d=Math.floor(diff/86400000),h=Math.floor(diff%86400000/3600000),m=Math.floor(diff%3600000/60000),s=Math.floor(diff%60000/1000);return d?d+'d '+h+'h':h?h+'h '+m+'m':m?m+'m '+s+'s':s+'s';}
function tickCountdowns(){const now=Date.now();document.querySelectorAll('[data-countdown-widget]').forEach(node=>{const value=node.querySelector('.countdown-value');if(value)value.textContent=countdownText(node,now);});}
function cachedCameraFilterName(value){return ['none','grayscale','sepia','halloween'].includes(value)?value:'none';}
function cachedCameraFilterCss(value){return ({none:'none',grayscale:'grayscale(1)',sepia:'sepia(1)',halloween:'saturate(1.35) contrast(1.15) hue-rotate(300deg)'})[cachedCameraFilterName(value)];}
function cachedCameraFilterOverlay(value,id){return cachedCameraFilterName(value)==='halloween'?`<span data-camera-filter-overlay="halloween" data-camera-filter-overlay-id="${esc(id||'')}" aria-hidden="true" style="position:absolute;inset:0;pointer-events:none;background:linear-gradient(135deg,rgba(249,115,22,.34),rgba(88,28,135,.42));mix-blend-mode:screen;opacity:.8;"></span>`:'';}
function initCachedCameraWidgets(widgets){const nodes=document.querySelectorAll('[data-camera-widget-id]');nodes.forEach(node=>{const id=node.getAttribute('data-camera-widget-id'),widget=(widgets||[]).find(item=>String(item.id)===String(id)),p=widget&&props(widget);if(!p||p.capture_enabled!==true||!navigator.mediaDevices||typeof navigator.mediaDevices.getUserMedia!=='function'||node.tagName!=='VIDEO')return;const facing=['user','environment','left','right'].includes(p.facing_mode)?p.facing_mode:'environment';const constraints={video:{facingMode:{ideal:facing},width:{ideal:1280,max:1280},height:{ideal:720,max:720},frameRate:{ideal:30,max:30}},audio:false};node.muted=true;node.autoplay=true;node.playsInline=true;navigator.mediaDevices.getUserMedia(constraints).then(stream=>{node.srcObject=stream;const result=typeof node.play==='function'?node.play():null;if(result&&typeof result.catch==='function')result.catch(()=>{});}).catch(()=>{});});}
function parseVideoWaitAfter(value){var text=String(value==null?'':value).trim().toLowerCase().replace(/\s*(?:seconds?|secs?|s)\s*$/,'').trim(),range=text.match(/^(\d+(?:\.\d+)?)\s*[-–—]\s*(\d+(?:\.\d+)?)$/),min,max;if(range){min=Number(range[1]);max=Number(range[2]);}else if(/^\d+(?:\.\d+)?$/.test(text)){min=max=Number(text);}else{return{min:0,max:0};}if(!Number.isFinite(min)||!Number.isFinite(max))return{min:0,max:0};min=Math.max(0,Math.min(86400,min));max=Math.max(0,Math.min(86400,max));if(max<min){var swap=min;min=max;max=swap;}return{min:min,max:max};}
function videoWaitAfterSeconds(value){var parsed=parseVideoWaitAfter(value);if(parsed.max<=parsed.min)return parsed.min;var random=Math.max(0,Math.min(.999999999,Math.random()));return Number.isInteger(parsed.min)&&Number.isInteger(parsed.max)?parsed.min+Math.floor(random*(parsed.max-parsed.min+1)):parsed.min+(parsed.max-parsed.min)*random;}
function videoWaitAfterHasDelay(value){return parseVideoWaitAfter(value).max>0;}
function shuffleCachedImagePlaylist(list){const a=list.slice();for(let i=a.length-1;i>0;i--){const j=Math.floor(Math.random()*(i+1)),t=a[i];a[i]=a[j];a[j]=t;}return a;}
function initCachedImageWidgets(widgets){const nodes=document.querySelectorAll('[data-image-widget-id]');nodes.forEach(node=>{const id=node.getAttribute('data-image-widget-id'),widget=(widgets||[]).find(item=>String(item.id)===String(id)),p=widget&&props(widget),list=p&&Array.isArray(p.playlist)&&p.playlist.length?p.playlist:(p&&p.url?[{url:p.url}]:[]);if(list.length<2)return;let ordered=p.shuffle?shuffleCachedImagePlaylist(list):list.slice(),index=0,timer=null,stopped=false;node.__imageStop&&node.__imageStop();const show=()=>{const item=ordered[index];if(item&&item.url)node.src=cachedAssetUrl(String(item.url));};const schedule=()=>{if(stopped)return;const item=ordered[index],seconds=Math.max(1,Math.min(3600,Number(item&&item.duration)||Number(p.slide_duration)||10));timer=setTimeout(advance,seconds*1000);};const advance=()=>{index++;if(index>=ordered.length){if(p.loop===false){stopped=true;return;}ordered=p.shuffle?shuffleCachedImagePlaylist(list):list.slice();index=0;}show();schedule();};show();schedule();node.__imageStop=()=>{stopped=true;if(timer)clearTimeout(timer);timer=null;};});}
function initCachedVideoWidgets(widgets){const nodes=document.querySelectorAll('[data-video-widget-id]');nodes.forEach(node=>{const id=node.getAttribute('data-video-widget-id'),widget=(widgets||[]).find(item=>String(item.id)===String(id)),p=widget&&props(widget),list=p&&Array.isArray(p.playlist)?p.playlist:[];if(!list.length)return;let index=0,waitTimer=null;const advance=()=>{const current=list[index]||{},wait=videoWaitAfterSeconds(current.wait_after);const go=()=>{waitTimer=null;index=(index+1)%list.length;node.src=cachedAssetUrl(String(list[index].url||''));if(typeof node.load==='function')node.load();const result=typeof node.play==='function'?node.play():null;if(result&&typeof result.catch==='function')result.catch(()=>{});};if(wait>0)waitTimer=setTimeout(go,Math.round(wait*1000));else go();};node.src=cachedAssetUrl(String(list[0].url||''));node.loop=list.length===1&&p.loop!==false&&!videoWaitAfterHasDelay(list[0]&&list[0].wait_after);node.onended=list.length>1||(list.length===1&&p.loop!==false&&videoWaitAfterHasDelay(list[0]&&list[0].wait_after))?advance:null;node.onerror=list.length>1?advance:null;});}
async function renderWidget(w){const t=normWidgetType(w),p=Object.assign({_widget_type:t},props(w));if(CACHED_INTERACTIVE_TYPES[t]){const rt=cachedRuntime();if(rt)return rt.buildWidgetHTML(Object.assign({},w,{widget_type:t}));}if(t==='sound'||t==='music')return `<div class="widget" data-cached-audio-widget-id="${esc(w.id||'')}" style="display:none" aria-hidden="true"></div>`;if(t==='weather')await loadWeather(p);else if(t==='calendar')await loadCalendar(p,w._layout_id||'',w.id);else if(t==='traffic')await loadTraffic(p,w.id);let inner='';
 if((t==='weather'||t==='calendar'||t==='traffic')&&Array.isArray(p.template_elements)&&p.template_elements.length) inner=templateHtml(Object.assign({},w,{props:p}));
 else if(t==='data-table-display'){const rt=cachedRuntime();if(rt&&rt.refreshDataTables)return rt.buildWidgetHTML(Object.assign({},w,{widget_type:t}));inner='<div style="background:#161b22;color:#f8fafc;padding:.5em;box-sizing:border-box;width:100%;height:100%">Table data requires a server connection</div>';}
 else if(t==='text') inner=`<div style="width:100%;height:100%;display:flex;align-items:${p.valign||'center'};justify-content:${p.align==='left'?'flex-start':p.align==='right'?'flex-end':'center'};color:${p.color||'#fff'};font-family:${cachedFontFamily(p)};font-size:${cachedResponsiveFontSize(Number(p.font_size||p.fontSize||24))};text-align:${p.align||'center'};">${esc(p.content||p.text||'Text')}</div>`;
 else if(t==='countdown') { const target=p.countdown_mode==='duration' ? Date.now() + Math.max(1,Number(p.duration_value||1))*({seconds:1000,minutes:60000,hours:3600000,days:86400000}[p.duration_unit||'minutes']||60000) : new Date(p.targetDate||'').getTime(); const diff=Math.max(0,target-Date.now()); const d=Math.floor(diff/86400000),h=Math.floor(diff%86400000/3600000),m=Math.floor(diff%3600000/60000),s=Math.floor(diff%60000/1000); const text=Number.isFinite(target)&&target>0?(d?d+'d '+h+'h':h?h+'h '+m+'m':m?m+'m '+s+'s':s+'s'):(p.expiry_text||'Choose a date and time'); inner=`<div style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;color:${p.color||'#fff'};font-family:${cachedFontFamily(p)};text-align:center;overflow:hidden;"><div style="font-size:${cachedResponsiveFontSize(countdownFontSize(p))};font-weight:800;line-height:1;white-space:nowrap;">${esc(text)}</div></div>`; }
 else if(t==='video') { const list=Array.isArray(p.playlist)&&p.playlist.length?p.playlist:(p.url?[{url:p.url}]:[]),u=String((list[0]||{}).url||''); const fit=['cover','contain','fill','none','scale-down'].includes(p.fit)?p.fit:'cover'; inner=`<video data-video-widget-id="${esc(w.id||'')}" src="${esc(cachedAssetUrl(u))}" autoplay playsinline preload="auto" ${p.loop !== false && list.length === 1 ? 'loop' : ''} ${p.muted||p.mute?'muted':''} style="width:100%;height:100%;object-fit:${fit};background:#000;"></video>`;}
 else if(t==='image') { const list=Array.isArray(p.playlist)&&p.playlist.length?p.playlist:(p.url?[{url:p.url}]:[]),u=String((list[0]||{}).url||''); const fit=['cover','contain','fill','none','scale-down'].includes(p.fit)?p.fit:'cover'; const imageRadius=cachedCornerRadiusCss(p),imageClip=cachedCornerRadiusClipCss(p); inner=`<img data-image-widget-id="${esc(w.id||'')}" src="${esc(cachedAssetUrl(u))}" alt="${esc(p.alt||'')}" style="width:100%;height:100%;object-fit:${fit};border-radius:${imageRadius};clip-path:${imageClip};-webkit-clip-path:${imageClip};">`; }
 else if(t==='camera') { if(p.addon_camera||p.addon_camera_error||p.source_type==='rtsp'||w._addon_type==='rtsp-stream'||p._addon_type==='rtsp-stream'){inner=`<div data-camera-offline="${esc(w.id||'')}" style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;background:#020617;color:#94a3b8;font:600 16px system-ui,sans-serif;text-align:center;">Camera available in the live player</div>`;}else{const cameraFilter=cachedCameraFilterName(p.filter);const facing=['user','environment','left','right'].includes(p.facing_mode)?p.facing_mode:'environment';if(p.capture_enabled===true) inner=`<div style="position:relative;width:100%;height:100%;background:#020617;color:#cbd5e1;"><video data-camera-widget-id="${esc(w.id||'')}" data-camera-filter="${cameraFilter}" autoplay playsinline muted style="width:100%;height:100%;object-fit:cover;background:#020617;filter:${cachedCameraFilterCss(cameraFilter)};"></video>${cachedCameraFilterOverlay(cameraFilter,w.id)}<span style="position:absolute;left:.5rem;bottom:.5rem;padding:.2rem .45rem;border-radius:.25rem;background:rgba(2,6,23,.75);font:600 12px system-ui;">Camera · ${esc(facing)}</span></div>`;else inner=`<div data-camera-widget-id="${esc(w.id||'')}" style="width:100%;height:100%;display:grid;place-items:center;border:1px dashed #334155;background:#020617;color:#94a3b8;font:600 14px system-ui;text-align:center;">📷 Camera preview<br><small style="font-weight:400;">capture disabled</small></div>`;}}
 else if(t==='video') { const list=Array.isArray(p.playlist)&&p.playlist.length?p.playlist:(p.url?[{url:p.url}]:[]), u=String((list[0]||{}).url||''); if(isYouTubeUrl(u)){ inner=`<iframe src="${esc(youtubeEmbedUrl(u,Object.assign({},p,{muted:true})))}" allow="autoplay; encrypted-media; picture-in-picture" allowfullscreen style="width:100%;height:100%;border:0;background:#000;"></iframe>`; } else { const fit=['cover','contain','fill','none','scale-down'].includes(p.fit)?p.fit:'cover'; inner=`<video src="${esc(cachedAssetUrl(u))}" autoplay playsinline preload="auto" ${p.loop !== false && list.length === 1 ? 'loop' : ''} ${p.muted||p.mute?'muted':''} style="width:100%;height:100%;object-fit:${fit};background:#000;"></video>`; } }
 else if(t==='clock') inner=`<div class="clock" data-clock data-clock-format="${esc(cachedClockFormat(p))}" style="white-space:nowrap;color:${p.color||'#fff'};font-family:${cachedFontFamily(p)};font-size:${cachedResponsiveFontSize(Number(p.font_size||p.fontSize||48))}"></div>`;
 else if(t==='datetime'||t==='date') inner=`<div class="date" data-date data-date-format="${esc(p.format||'dddd, MMMM D')}" style="color:${p.color||'#fff'};font-family:${cachedFontFamily(p)};font-size:${cachedResponsiveFontSize(Number(p.font_size||p.fontSize||36))}"></div>`;
 else if(t==='traffic'){const all=cachedTrafficEvents(p),key=p.traffic_variable||'traffic_summary',events=key==='traffic_crashes_closures'?all.filter(e=>{const kind=cachedTrafficKind(e);return kind.includes('crash')||kind.includes('closure');}):all,limit=Math.max(1,Math.min(10,Number(p.max_events)||3)),summary=events.length||p.hide_if_empty===false?cachedTrafficVariableText(p,key):'',rows=events.slice(0,limit).map(e=>`<div style="padding:.35rem 0;border-bottom:1px solid rgba(148,163,184,.25);"><b>${esc(e.category||'Event')}</b> · ${esc(e.road||'Road')} ${esc(e.direction||'')}<br><small>${esc(e.description||'')}</small></div>`).join(''),body=rows||(p._traffic_data&&p._traffic_data.available===false?'Traffic data unavailable':p.hide_if_empty===false?'<div>No active traffic events</div>':'');inner=`<div style="width:100%;height:100%;box-sizing:border-box;overflow:hidden;padding:.6rem;color:#fff;background:rgba(30,41,59,.55);font-family:system-ui,sans-serif;"><div style="font-weight:700;">🚧 ${esc(p.area_label||'Traffic')}</div>${summary?`<div style="font-size:1.15em;font-weight:700;margin-top:.35rem;">${esc(summary)}</div>`:''}<div style="font-size:.85em;margin-top:.4rem;">${body}</div>${cachedOfflineNote(p._traffic_data)}</div>`;}
 else if(t==='rectangle') {const shapeMode=String(p.shape_mode||'rectangle'),radius=shapeMode==='circle'?'50%':(shapeMode==='pill'?'999px':cachedCornerRadiusCss(p)); inner=`<div style="width:100%;height:100%;background:${p.color||'#e94560'};opacity:${cachedOpacity(p.opacity)};border-radius:${radius};"></div>`;}
 else if(t==='news'||(t==='webpage'&&/^(rss|atom|rss_atom|rss-atom|feed)$/i.test(String(p.web_type||'')))){const rt=cachedRuntime();if(rt&&rt.embedRss&&typeof rt.buildWidgetHTML==='function')return rt.buildWidgetHTML(Object.assign({},w,{widget_type:'webpage',props:Object.assign({},p,{web_type:'rss'})}));inner=`<div style="width:100%;height:100%;display:grid;place-items:center;border:1px dashed #334155;color:#94a3b8;">RSS / Atom feed</div>`;}
 else if(t==='webpage') inner=`<iframe src="${esc(p.url||'about:blank')}" style="width:100%;height:100%;border:0;"></iframe>`;
 else if(t==='weather') inner=cachedClassicWeather(p);
 else if(t==='calendar') inner=`<div style="width:100%;height:100%;display:grid;place-items:center;color:${p.color||'#fff'};font-size:4rem;">${esc(p.label||'Calendar')}</div>`;
 else inner=`<div style="width:100%;height:100%;display:grid;place-items:center;border:1px dashed #334155;color:#94a3b8;">${esc(t||'widget')}</div>`;
 if(t==='countdown'){const mode=p.countdown_mode==='duration'?'duration':'date',started=Date.now(),durationValue=Math.max(1,Number(p.duration_value||1)),durationUnit=p.duration_unit||'minutes',target=p.targetDate||'',fake={getAttribute:(name)=>({'data-countdown-mode':mode,'data-countdown-duration-value':durationValue,'data-countdown-duration-unit':durationUnit,'data-countdown-started-at':started,'data-countdown-target-date':target,'data-countdown-expiry-text':p.expiry_text||'Time\u2019s up!','data-countdown-invalid-text':'Choose a date and time'}[name]||'')},text=countdownText(fake,started);inner=`<div data-countdown-widget data-countdown-mode="${esc(mode)}" data-countdown-duration-value="${durationValue}" data-countdown-duration-unit="${esc(durationUnit)}" data-countdown-started-at="${started}" data-countdown-target-date="${esc(target)}" data-countdown-expiry-text="${esc(p.expiry_text||'Time\u2019s up!')}" style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;color:${p.color||'#fff'};font-family:${cachedFontFamily(p)};text-align:center;overflow:hidden;"><div class="countdown-value" style="font-size:${cachedResponsiveFontSize(countdownFontSize(p))};font-weight:800;line-height:1;white-space:nowrap;">${esc(text)}</div></div>`;}
 const outputWidget=w;
 return `<div class="widget" style="${styleFor(outputWidget)}">${inner}</div>`;}
const cachedAudio={};
function cachedAudioHash(w){const p=props(w),pl=Array.isArray(p.playlist)?p.playlist.map(t=>(t&&t.name)+':'+(t&&t.url)).join('|'):'';return [p.priority||10,p.volume!==undefined?p.volume:0.7,p.shuffle?'1':'0',p.replay===false?'0':'1',p.trigger_mode||'auto',pl].join(';');}
function cachedShuffle(list){const a=list.slice();for(let i=a.length-1;i>0;i--){const j=Math.floor(Math.random()*(i+1));[a[i],a[j]]=[a[j],a[i]];}return a;}
function cachedPlayTrack(st){if(!st.playlist.length)return;const track=st.playlist[st.index]||{};st.audio.src=cachedAssetUrl(track.url||'');const pr=st.audio.play();if(pr&&pr.catch)pr.catch(()=>{});}
function initCachedAudioWidgets(widgets){const seen={};(widgets||[]).forEach(w=>{const t=normWidgetType(w);if(t!=='sound'&&t!=='music')return;const p=props(w),list=Array.isArray(p.playlist)?p.playlist.filter(x=>x&&x.url):[];if(!list.length||!w.id)return;seen[w.id]=1;const hash=cachedAudioHash(w),old=cachedAudio[w.id];if(old&&old.hash===hash)return;if(old){try{old.audio.pause();old.audio.removeAttribute('src');}catch(_e){}}const audio=new Audio();audio.preload='auto';audio.loop=false;audio.volume=Math.max(0,Math.min(1,p.volume!==undefined?Number(p.volume):0.7));const st={audio,hash,props:p,original:list.slice(),playlist:p.shuffle?cachedShuffle(list):list.slice(),index:0};audio.addEventListener('ended',()=>{st.index++;if(st.index>=st.playlist.length){if(p.replay===false){audio.pause();return;}if(p.shuffle)st.playlist=cachedShuffle(st.original);st.index=0;}cachedPlayTrack(st);});audio.addEventListener('error',()=>{st.index++;if(st.index<st.playlist.length)cachedPlayTrack(st);});cachedAudio[w.id]=st;if(p.trigger_mode!=='button')cachedPlayTrack(st);});Object.keys(cachedAudio).forEach(id=>{if(!seen[id]){try{cachedAudio[id].audio.pause();cachedAudio[id].audio.removeAttribute('src');}catch(_e){}delete cachedAudio[id];}});}
function playCachedSound(id){const st=cachedAudio[id];if(!st)return;st.index=0;if(st.props&&st.props.shuffle)st.playlist=cachedShuffle(st.original);cachedPlayTrack(st);}
function cachedFormBusy(){const a=typeof document!=='undefined'?document.activeElement:null;if(a&&a.closest&&a.closest('[data-interactive-widget-id]'))return true;return Array.from(document.querySelectorAll('[data-interactive-value="value"]')).some(i=>i.value);}
function wireCachedInteractive(layout){const rt=cachedRuntime(),root=document.getElementById('player');if(!rt||!root||!(layout&&(layout.interactive||layout.data_capture)))return;const widgets=(layout.widgets||[]).map(w=>Object.assign({},w,{widget_type:normWidgetType(w)}));if(rt.bindInteractiveKeyboardRuntime)rt.bindInteractiveKeyboardRuntime(root);if(rt.bindInteractiveIdleReset)rt.bindInteractiveIdleReset(root,layout);root.querySelectorAll('.interactive-live-button').forEach(btn=>{btn.onclick=async()=>{const action=btn.dataset.interactiveAction;if(action==='play_sound'){playCachedSound(btn.dataset.interactiveSoundId);return;}if(action!=='submit_page'||btn.disabled||typeof rt.runInteractiveSubmit!=='function')return;const old=btn.textContent;btn.disabled=true;btn.textContent='Sending…';try{await rt.runInteractiveSubmit(cachedClientId,layout,widgets,root);}finally{btn.disabled=false;btn.textContent=old;}};});}
let cachedThanksShown=false;
function showCachedThanks(layout){if(cachedThanksShown||typeof location==='undefined')return;cachedThanksShown=true;let q;try{q=new URLSearchParams(location.search);}catch(_e){return;}if(q.get('thanks')===null)return;try{history.replaceState(null,'',location.pathname);}catch(_e){}const rt=cachedRuntime(),root=document.getElementById('player');if(q.get('thanks')==='1'&&rt&&rt.interactiveThankYou&&root&&layout&&layout.data_capture)rt.interactiveThankYou(root,layout.data_capture);}
function tickClocks(){const now=new Date();document.querySelectorAll('[data-clock]').forEach(e=>e.textContent=cachedClockText(now,e.getAttribute('data-clock-format')||'HH:mm'));document.querySelectorAll('[data-date]').forEach(e=>e.textContent=cachedDateText(now,e.getAttribute('data-date-format')||'dddd, MMMM D'));tickCountdowns();}
function applyOrientation(value){const v=String(value||'normal');document.body.dataset.orientation=['normal','flipped','rotated_left','rotated_right'].includes(v)?v:'normal';}
async function loadLayout(){try{const r=await fetch('/assigned-layout.json?ts='+Date.now(),{cache:'no-store'});if(!r.ok)throw new Error('no assigned layout');const txt=await readTextBounded(r,4*1024*1024);try{const c=await fetch('/api/client-config.json?ts='+Date.now(),{cache:'no-store'});if(c.ok)applyOrientation(JSON.parse(await readTextBounded(c,256*1024)).orientation);}catch(_e){}if(txt===currentHash)return;currentHash=txt;const layout=JSON.parse(txt);const layoutId=String(layout.id||layout.layout_id||'');document.documentElement.dataset.ripleyOrientation=layout.canvas_orientation==='portrait'?'portrait':'landscape';const ws=(layout.widgets||[]).map(w=>Object.assign({_layout_id:layoutId},w)).slice().sort((a,b)=>(a.z||0)-(b.z||0));const rendered=await Promise.all(ws.map(renderWidget));document.getElementById('player').innerHTML=rendered.join('')||'<div class="fallback"><div><strong>Empty Layout</strong></div></div>';tickClocks();initCachedImageWidgets(ws);initCachedVideoWidgets(ws);initCachedCameraWidgets(ws);initCachedAudioWidgets(ws);wireCachedInteractive(layout);showCachedThanks(layout);}catch(e){if(!currentHash)document.getElementById('player').innerHTML='<div class="fallback"><div><strong>Waiting for cached assigned layout</strong><span>'+esc(e.message)+'</span></div></div>';}}
setInterval(tickClocks,1000);setInterval(loadLayout,5000);setInterval(()=>{fetch('/api/live-available',{cache:'no-store'}).then(r=>r.ok?r.json():null).then(j=>{if(j&&j.available===true)window.location.replace('/');}).catch(()=>{});},30000);setInterval(()=>{if(cachedFormBusy())return;currentHash='';loadLayout().catch(()=>{});},15*60*1000);loadLayout();

// === Cursor auto-hide (3.5s default, configurable via /api/cursor-config.json) ===
let __cursorIdle = Date.now();
const __cursorShow = () => { __cursorIdle = Date.now(); document.documentElement.style.cursor = 'default'; };
['pointermove','pointerdown','pointerup','mousemove','mousedown','mouseup','touchstart','touchmove','wheel','keydown','scroll'].forEach(ev =>
  window.addEventListener(ev, __cursorShow, { capture: true, passive: true }));
let __cursorHideSecs = 3.5;
async function __cursorLoadConfig() {
  try {
    const r = await fetch('/api/cursor-config.json', { cache: 'no-store' });
    if (r.ok) { const c = JSON.parse(await readTextBounded(r, 64 * 1024)); __cursorHideSecs = Number(c.hide_secs) || 3.5; }
  } catch (e) {}
}
setInterval(() => {
  if (Date.now() - __cursorIdle > __cursorHideSecs * 1000) {
    document.documentElement.style.cursor = 'none';
  }
}, 200);
__cursorLoadConfig();
</script></body></html>'''


# Live-server redirect: when the configured Screentra Cast server is reachable, the
# kiosk browser should hit the server's /player.html so it gets the real
# widget renderers (weather/calendar/clock/iframe/...). When the server is
# unreachable, fall back to the cached PLAYER_HTML so the player still shows
# the last cached layout offline.
LIVE_PROBE_TIMEOUT_SECS = float(os.environ.get('RIPLEY_LIVE_PROBE_TIMEOUT', '0.6'))
ENABLE_LIVE_PLAYER_REDIRECT = os.environ.get('SCREENTRA_LIVE_PLAYER_REDIRECT', '').strip().lower() in ('1', 'true', 'yes')

# Keep the no-layout diagnostic page available at /no-layout.html for later
# re-enablement, but do not replace a working display with it during the
# temporary stale-assignment policy.
# The client-local admin webpage is retired. Keep the implementation in this
# source for rollback, but do not expose its routes from any renderer port.
LOCAL_ADMIN_ENABLED = False
SHOW_NO_LAYOUT_SCREEN = False

_prefetch = None
_prefetch_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'screentra-player-prefetch.py')
if os.path.isfile(_prefetch_path):
    _prefetch_spec = importlib.util.spec_from_file_location('screentra_player_prefetch', _prefetch_path)
    _prefetch = importlib.util.module_from_spec(_prefetch_spec)
    sys.modules['screentra_player_prefetch'] = _prefetch
    _prefetch_spec.loader.exec_module(_prefetch)

_emergency = None
_emergency_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'screentra-player-emergency.py')
if os.path.isfile(_emergency_path):
    _emergency_spec = importlib.util.spec_from_file_location('screentra_player_emergency', _emergency_path)
    _emergency = importlib.util.module_from_spec(_emergency_spec)
    sys.modules['screentra_player_emergency'] = _emergency
    _emergency_spec.loader.exec_module(_emergency)


def resolve_cached_asset_url(url, cache_dir, server_url=''):
    if _prefetch is None:
        value = str(url or '')
        return value if not (value.startswith('/uploads/') and server_url) else str(server_url).rstrip('/') + value
    return _prefetch.renderer_asset_url(url, cache_dir, server_url)


def _client_install_dir() -> Path:
    env = os.environ.get('RIPLEY_CLIENT_DIR', '').strip()
    if env:
        return Path(env)
    return Path.home() / '.local/share/screentra-client'


def _shared_current_server_url() -> str | None:
    """Read the shared current-server file written by the heartbeat agent."""
    try:
        server_path = _client_install_dir() / 'server'
        if server_path.exists():
            server = _read_real_file(server_path, 4096).decode('utf-8').strip().rstrip('/')
            if server:
                return server
    except Exception:
        pass
    return None


def _servers_json_has_url() -> bool:
    try:
        path = _client_install_dir() / 'servers.json'
        if not path.exists():
            return False
        payload = json.loads(_read_real_file(path, MAX_JSON_FILE_BYTES).decode('utf-8'))
    except Exception:
        return False
    raw = payload.get('servers') if isinstance(payload, dict) else payload
    if not isinstance(raw, list):
        return False
    return any(isinstance(item, str) and item.strip() for item in raw)


def _is_unadopted() -> bool:
    """True when this player has no configured server URL yet."""
    return _shared_current_server_url() is None and not _servers_json_has_url()


def _adoption_state_code() -> str | None:
    try:
        path = _client_install_dir() / 'adoption-state.json'
        if not path.exists():
            return None
        payload = json.loads(_read_real_file(path, 4096).decode('utf-8'))
    except Exception:
        return None
    code = payload.get('code') if isinstance(payload, dict) else None
    if isinstance(code, str) and re.fullmatch(r'\d{6}', code):
        return code
    return None


def _legacy_or_heartbeat_pairing_code(client_id: str | None) -> str | None:
    last_path = Handler.cache_dir / 'last-heartbeat.json' if getattr(Handler, 'cache_dir', None) else None
    if last_path is not None and last_path.exists():
        try:
            last = _read_json_file(last_path, {})
            code = last.get('pairing_code')
            if isinstance(code, str) and code.strip():
                return code.strip()
        except Exception:
            pass
    if client_id:
        try:
            return client_pairing_code(client_id)
        except Exception:
            return None
    return None


def _status_pairing_code(client_id: str | None) -> str | None:
    if _is_unadopted():
        return _adoption_state_code()
    return _legacy_or_heartbeat_pairing_code(client_id)


def _waiting_for_adoption_html() -> str:
    status = {}
    try:
        status = _nl_status()
    except Exception:
        status = {}
    hostname = html.escape(str(status.get('hostname') or socket.gethostname() or 'unknown'))
    client_id = html.escape(str(status.get('client_id') or _client_id_from_env() or _client_id_from_cache() or 'unknown'))
    code = status.get('pairing_code') or _adoption_state_code() or '------'
    code = html.escape(str(code))
    display_index = int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0'))
    return f'''<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<meta http-equiv="refresh" content="2" />
<title>Waiting for adoption · display {display_index}</title>
<style>
  html, body {{
    margin: 0; height: 100%;
    background: #0b1220; color: #e2e8f0;
    font-family: ui-sans-serif, system-ui, -apple-system, Segoe UI, sans-serif;
  }}
  main {{
    min-height: 100%;
    display: flex; flex-direction: column;
    align-items: center; justify-content: center;
    text-align: center; padding: 4vh 4vw; box-sizing: border-box;
  }}
  h1 {{
    margin: 0 0 1.2rem; font-size: clamp(2rem, 5vw, 3.4rem); font-weight: 700;
    letter-spacing: .02em;
  }}
  .label {{
    margin-top: 1.4rem; color: #94a3b8; font-size: clamp(1rem, 2vw, 1.3rem);
    text-transform: uppercase; letter-spacing: .16em;
  }}
  .value {{
    margin-top: .35rem; font-size: clamp(1.4rem, 3.4vw, 2.2rem); font-weight: 600;
    word-break: break-all;
  }}
  .code {{
    margin-top: .4rem;
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    font-size: clamp(3.4rem, 12vw, 7.5rem);
    font-weight: 700; letter-spacing: .28em;
    color: #38bdf8;
  }}
  .hint {{
    margin-top: 2rem; color: #94a3b8; font-size: clamp(1rem, 2vw, 1.25rem);
    max-width: 42rem; line-height: 1.45;
  }}
</style>
</head>
<body>
<main>
  <h1>Waiting for adoption</h1>
  <div class="label">Hostname</div>
  <div class="value" id="hostname">{hostname}</div>
  <div class="label">Client ID</div>
  <div class="value" id="clientId">{client_id}</div>
  <div class="label">Adoption code</div>
  <div class="code" id="adoptionCode">{code}</div>
  <p class="hint">Confirm this code on the Screentra Cast server to adopt this display. The code rotates automatically.</p>
</main>
<script>
  async function refreshAdoption() {{
    try {{
      const response = await fetch('/api/status.json', {{ cache: 'no-store' }});
      if (!response.ok) return;
      const status = await response.json();
      if (!status.unadopted) {{
        window.location.reload();
        return;
      }}
      if (status.hostname) document.getElementById('hostname').textContent = status.hostname;
      if (status.client_id) document.getElementById('clientId').textContent = status.client_id;
      if (status.pairing_code) document.getElementById('adoptionCode').textContent = status.pairing_code;
    }} catch (error) {{}}
  }}
  setInterval(refreshAdoption, 2000);
</script>
</body>
</html>'''


def _live_player_url() -> str | None:
    """Return the server URL the kiosk should redirect to, or None if offline."""
    server = _shared_current_server_url() or os.environ.get('RIPLEY_SERVER_URL', '').strip()
    server = (server or '').rstrip('/')
    if not server or not (server.startswith('http://') or server.startswith('https://')):
        return None
    return server


def _client_id_from_env() -> str | None:
    cid = os.environ.get('RIPLEY_CLIENT_ID', '').strip()
    return cid or None


def _client_id_from_cache() -> str | None:
    try:
        cid_path = Path.home() / '.local/share/screentra-client/client-id'
        if cid_path.exists():
            v = _read_real_file(cid_path, 4096).decode('utf-8').strip()
            return v or None
    except Exception:
        pass
    return None


def _connector_for_display_index(display_index: int) -> str | None:
    """Return the connector name (e.g. 'DP-2') for a given display_index.

    Sources (tried in order):
      1. The display-governance mapping in config.json.
      2. /sys/class/drm (live kernel enumeration, fallback if config.json
         is missing or stale).
    Returns None when no physical connector matches.
    """
    try:
        gov_path = Path.home() / '.local/share/screentra-client/config.json'
        if gov_path.exists():
            cfg = _read_json_file(gov_path, {})
            for d in (cfg.get('last_detected_displays') or []):
                if int(d.get('display_index', -1)) == int(display_index):
                    con = d.get('connector')
                    if con and con != 'virtual-0':
                        return con
    except Exception:
        pass
    try:
        sysfs_root = Path('/sys/class/drm')
        if sysfs_root.is_dir():
            cards = []
            for d in sorted(sysfs_root.iterdir()):
                if d.name.startswith('card') and '-' in d.name:
                    status_path = d / 'status'
                    if not status_path.exists():
                        continue
                    if _read_bounded_path(status_path, 64).strip() != 'connected':
                        continue
                    mode_path = d / 'modes'
                    if mode_path.exists():
                        cards.append(d.name)
            cards.sort()
            if 0 <= display_index < len(cards):
                # card0-DP-2 → 'DP-2'
                name = cards[display_index]
                if '-' in name and name.split('-', 1)[1].startswith('card') is False:
                    return name.split('-', 1)[1]
                return name
    except Exception:
        return None
    return None


def _server_reachable(server_url: str, timeout: float) -> bool:
    """Probe the server with a short HTTPS GET on /api/version. Cheap and fast."""
    import ssl as _ssl
    import socket as _socket
    import urllib.request as _ur
    from urllib.parse import urlparse as _urlparse
    try:
        u = _urlparse(server_url)
        host = u.hostname
        port = u.port or (443 if u.scheme == 'https' else 80)
        path = u.path.rstrip('/') + '/api/version'
        # Cheap TCP reachability check first
        try:
            with _socket.create_connection((host, port), timeout=timeout):
                pass
        except Exception:
            return False
        ctx = None
        if u.scheme == 'https':
            ca_candidates = []
            env_ca = os.environ.get('RIPLEY_CA_CERT')
            if env_ca:
                ca_candidates.append(Path(env_ca))
            ca_candidates.append(Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt')
            for cafile in ca_candidates:
                if cafile.exists():
                    try:
                        ctx = _ssl.create_default_context(cafile=str(cafile))
                        break
                    except Exception:
                        ctx = None
            # No CA available: fail closed and keep the cached fallback page.
            if ctx is None:
                return False
        req = _ur.Request((u.scheme + '://' + (host if not u.port else f'{host}:{port}') + path), method='GET')
        with _ur.urlopen(req, timeout=timeout, context=ctx) as r:
            return 200 <= r.status < 500
    except _ur.HTTPError as exc:
        # /api/version is authenticated; a 401 still proves the server and
        # pinned TLS connection are reachable, so let the caller continue to
        # the client-token capability exchange.
        return 200 <= exc.code < 500
    except Exception:
        return False


def _post_emergency_ack(cache_dir: Path, payload: dict) -> dict:
    """POST the overlay ack to the server with the enrolled client token."""
    if _emergency is None:
        return {'ok': False, 'error': 'emergency support unavailable'}
    display_index = int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0'))
    model = _emergency.overlay_model(cache_dir, display_index)
    state = str(payload.get('state') or '')
    alert = model.get('alert') or {}
    alert_id = str(payload.get('alert_id') or alert.get('id') or '')
    try:
        version = int(payload.get('version') or alert.get('version') or 1)
    except (TypeError, ValueError):
        version = 1
    if state not in ('received', 'displayed', 'cleared') or not alert_id:
        return {'ok': False, 'error': 'invalid ack'}
    if _emergency.already_acked(cache_dir, alert_id, version, display_index, state):
        return {'ok': True, 'duplicate': True}
    if state == 'displayed' and not _emergency.already_acked(cache_dir, alert_id, version, display_index, 'received'):
        received = dict(payload)
        received['state'] = 'received'
        nested = _post_emergency_ack(cache_dir, received)
        if not nested.get('ok'):
            return nested
    server = _live_player_url()
    client_id = _client_id_from_env() or _client_id_from_cache()
    token = _client_auth_token(cache_dir)
    if not server or not client_id or not token:
        # Keep the overlay; retry on the next paint/poll.
        return {'ok': False, 'error': 'server unavailable'}
    body = json.dumps(_emergency.ack_payload({'id': alert_id, 'version': version}, display_index, state)).encode()
    req = urllib.request.Request(
        server.rstrip('/') + '/api/clients/' + urllib.parse.quote(client_id, safe='') + '/emergency-ack',
        data=body,
        headers={'Content-Type': 'application/json', 'X-SCREENTRA-CLIENT-TOKEN': token},
        method='POST',
    )
    try:
        parsed = urllib.parse.urlparse(server)
        context = None
        if parsed.scheme == 'https':
            for cafile in (
                os.environ.get('RIPLEY_CA_CERT', ''),
                str(Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt'),
            ):
                if cafile and Path(cafile).exists():
                    try:
                        context = ssl.create_default_context(cafile=cafile)
                        break
                    except Exception:
                        continue
        with urllib.request.urlopen(req, timeout=8, context=context) as response:
            if getattr(response, 'status', 200) >= 400:
                return {'ok': False, 'error': 'ack rejected'}
        _emergency.mark_acked(cache_dir, alert_id, version, display_index, state)
        return {'ok': True}
    except Exception as error:
        return {'ok': False, 'error': _bound_text(str(error), MAX_ERROR_BYTES)}


def _client_auth_token(cache_dir: Path) -> str:
    try:
        return _read_real_file(cache_dir.parent / 'client-auth-token', 4096).decode('utf-8').strip()
    except Exception:
        return ''


def _heartbeat_has_live_assignment(cache_dir: Path) -> bool:
    """Allow live-player redirect only after a recent valid assignment sync."""
    try:
        status = _read_json_file(cache_dir / 'last-heartbeat.json', {})
        return status.get('connection') == 'online' and bool(status.get('assigned_layout_id'))
    except Exception:
        return False


def _fetch_player_capability(server_url: str, client_id: str, display_index: int, cache_dir: Path) -> str | None:
    """Exchange the local client credential for a short-lived browser token."""
    token = _client_auth_token(cache_dir)
    if not token:
        return None
    import ssl as _ssl
    import urllib.request as _ur
    try:
        parsed = urllib.parse.urlparse(server_url)
        if parsed.scheme not in ('http', 'https') or not parsed.hostname:
            return None
        base = server_url.rstrip('/')
        endpoint = f'{base}/api/clients/{urllib.parse.quote(client_id, safe="")}/player-capability/{display_index}'
        req = _ur.Request(endpoint, headers={'X-SCREENTRA-CLIENT-TOKEN': token}, method='GET')
        ctx = None
        if parsed.scheme == 'https':
            for cafile in (
                os.environ.get('RIPLEY_CA_CERT', ''),
                str(Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt'),
            ):
                if cafile and Path(cafile).exists():
                    try:
                        ctx = _ssl.create_default_context(cafile=cafile)
                        break
                    except Exception:
                        pass
            if ctx is None:
                return None
        with _ur.urlopen(req, timeout=LIVE_PROBE_TIMEOUT_SECS, context=ctx) as response:
            raw = response.read(32 * 1024 + 1)
            if len(raw) > 32 * 1024:
                return None
        value = json.loads(raw.decode('utf-8')).get('capability')
        return value if isinstance(value, str) and 64 <= len(value) <= 16 * 1024 else None
    except Exception:
        return None


def _live_player_redirect_html(server_url: str, display_index: int, connector: str | None = None, client_id: str | None = None, capability: str | None = None, renderer_url: str | None = None) -> str:
    """Return a redirect to the live server for a physical connector."""
    if not connector or connector == 'virtual-0':
        raise ValueError('physical display connector is required')
    safe_server = server_url.replace('"', '%22')
    target = f'{safe_server.rstrip("/")}/player.html?display={urllib.parse.quote(connector)}'
    if client_id:
        target += f'&client_id={urllib.parse.quote(client_id, safe="")}'
    if capability:
        target += f'#player_capability={urllib.parse.quote(capability, safe="")}'
        if renderer_url:
            target += f'&renderer_url={urllib.parse.quote(renderer_url, safe="")}'
    return (
        '<!doctype html><html><head>'
        f'<meta http-equiv="refresh" content="0; url={target}">'
        f'<title>Screentra Cast Live Player</title>'
        '<style>html,body{margin:0;height:100%;background:#000;color:#94a3b8;font-family:system-ui,sans-serif;}'
        '.wrap{display:grid;place-items:center;height:100%}</style>'
        '</head><body><div class="wrap">'
        f'<div>Connecting to live player…</div>'
        f'<script>window.location.replace({json.dumps(target)});</script>'
        '</div></body></html>'
    )


# === Offline interactive forms (0.1.14) =====================================
# A form submitted while the server is unreachable is kept in a durable on-disk spool (the user's home directory on
# the root filesystem, never the Chromium tmpfs profile) and sent once the server answers again.  Each record keeps
# the client-chosen UUID (the server treats a replay as a duplicate) and the layout revision + schema version it was
# collected under.

OFFLINE_SPOOL_MAX_RECORDS = 5000
OFFLINE_SPOOL_MAX_AGE_SECONDS = 14 * 24 * 3600
OFFLINE_SPOOL_FLUSH_INTERVAL_SECONDS = 20
OFFLINE_SUBMIT_TIMEOUT_SECONDS = 6.0
MAX_OFFLINE_RECORD_BYTES = 128 * 1024
OFFLINE_PERMANENT_REJECT_STATUSES = (400, 404, 409, 410, 413, 422)


def _offline_spool_dir() -> Path:
    override = os.environ.get('RIPLEY_OFFLINE_SPOOL_DIR', '').strip()
    return Path(override) if override else Path.home() / '.local/share/screentra-client/offline-spool'


class OfflineSpool:
    """Durable, filesystem-backed queue of form records (one JSON file per record, oldest first)."""
    REJECTED_MAX = 500
    MAX_RECORD_BYTES = MAX_OFFLINE_RECORD_BYTES
    _UUID_RE = __import__('re').compile(r"[0-9a-fA-F]{8}-(?:[0-9a-fA-F]{4}-){3}[0-9a-fA-F]{12}\Z")
    _NAME_RE = __import__('re').compile(r"^(\d{13})-([0-9a-f-]{36})-\d+\.json$")

    def __init__(self, root, max_records=OFFLINE_SPOOL_MAX_RECORDS, max_age_seconds=OFFLINE_SPOOL_MAX_AGE_SECONDS, clock=time.time):
        self.root = Path(root)
        self.records_dir = self.root / 'records'
        self.rejected_dir = self.root / 'rejected'
        self.max_records = max_records
        self.max_age_seconds = max_age_seconds
        self.clock = clock
        self._last_ms = -1
        self._sequence = 0
        self._lock = threading.Lock()

    def _ensure_dirs(self):
        for directory in (self.root, self.records_dir, self.rejected_dir):
            directory.mkdir(mode=0o700, parents=True, exist_ok=True)
            os.chmod(directory, 0o700)

    @staticmethod
    def _json_bytes(value):
        return json.dumps(value, ensure_ascii=False, separators=(',', ':')).encode('utf-8')

    @staticmethod
    def _atomic_write(directory, target, data):
        fd, name = tempfile.mkstemp(prefix='.tmp-', dir=directory)
        try:
            with os.fdopen(fd, 'wb') as stream:
                stream.write(data)
                stream.flush()
                os.fchmod(stream.fileno(), 0o600)
                os.fsync(stream.fileno())
            os.replace(name, target)
            dfd = os.open(directory, os.O_RDONLY | getattr(os, 'O_DIRECTORY', 0))
            try:
                os.fsync(dfd)
            finally:
                os.close(dfd)
        finally:
            try:
                os.unlink(name)
            except FileNotFoundError:
                pass

    def _files(self):
        if not self.records_dir.is_dir():
            return []
        return sorted(p for p in self.records_dir.glob('*.json') if p.is_file())

    def _queued_time(self, path, envelope=None):
        match = self._NAME_RE.match(path.name)
        if match:
            return int(match.group(1)) / 1000.0
        try:
            envelope = envelope if envelope is not None else json.loads(path.read_text(encoding='utf-8'))
            return float(envelope['queued_at'])
        except Exception:
            return 0.0

    def _has_id(self, rid):
        return any(self.records_dir.glob(f'*-{rid}-*.json')) if self.records_dir.is_dir() else False

    def enqueue(self, record):
        if not isinstance(record, dict) or not isinstance(record.get('id'), str) or not self._UUID_RE.fullmatch(record['id']):
            raise ValueError('record id must be a UUID string')
        payload = self._json_bytes(record)
        if len(payload) > self.MAX_RECORD_BYTES:
            raise ValueError('record exceeds 128 KiB')
        rid = record['id'].lower()
        with self._lock:
            self._ensure_dirs()
            if self._has_id(rid):
                return {'status': 'duplicate', 'id': record['id'], 'pending': self.count()}
            now = float(self.clock())
            ms = max(int(now * 1000), self._last_ms + 1)
            self._last_ms = ms
            self._sequence += 1
            target = self.records_dir / f'{ms:013d}-{rid}-{self._sequence:08d}.json'
            self._atomic_write(self.records_dir, target, self._json_bytes({'record': record, 'queued_at': now, 'attempts': 0}))
            dropped = self.prune()
            return {'status': 'queued', 'id': record['id'], 'pending': self.count(), 'dropped': dropped}

    def _read_dropped(self):
        try:
            return max(0, int(json.loads((self.root / 'stats.json').read_text(encoding='utf-8')).get('dropped_total', 0)))
        except Exception:
            return 0

    def prune(self):
        self._ensure_dirs()
        cutoff = float(self.clock()) - self.max_age_seconds
        keep, dropped = [], 0
        for path in self._files():
            if self._queued_time(path) < cutoff:
                try:
                    path.unlink()
                    dropped += 1
                except FileNotFoundError:
                    pass
            else:
                keep.append(path)
        for path in keep[:max(0, len(keep) - self.max_records)]:
            try:
                path.unlink()
                dropped += 1
            except FileNotFoundError:
                pass
        if dropped:
            self._atomic_write(self.root, self.root / 'stats.json', self._json_bytes({'dropped_total': self._read_dropped() + dropped}))
        return dropped

    def pending(self, limit=None):
        result = []
        for path in self._files():
            try:
                env = json.loads(path.read_text(encoding='utf-8'))
                if not isinstance(env, dict) or not isinstance(env.get('record'), dict) or not isinstance(env['record'].get('id'), str):
                    raise ValueError('missing record id')
            except FileNotFoundError:
                continue
            except (OSError, ValueError, TypeError):
                self._ensure_dirs()
                try:
                    os.replace(path, self.rejected_dir / (path.name + '.corrupt'))
                except FileNotFoundError:
                    pass
                continue
            result.append((path, env))
            if limit is not None and len(result) >= max(0, limit):
                break
        return result

    def count(self):
        return len(self._files())

    def remove(self, path):
        try:
            Path(path).unlink()
        except FileNotFoundError:
            pass

    def reject(self, path, status, body):
        self._ensure_dirs()
        path = Path(path)
        try:
            env = json.loads(path.read_text(encoding='utf-8'))
        except (OSError, ValueError):
            env = {}
        if isinstance(body, str):
            body = body[:2000]
        env['rejected_status'] = status
        env['rejected_body'] = body
        env['rejected_at'] = float(self.clock())
        self._atomic_write(self.rejected_dir, self.rejected_dir / path.name, self._json_bytes(env))
        self.remove(path)
        rejected = sorted(p for p in self.rejected_dir.iterdir() if p.is_file())
        for old in rejected[:max(0, len(rejected) - self.REJECTED_MAX)]:
            try:
                old.unlink()
            except FileNotFoundError:
                pass

    def stats(self):
        files = self._files()
        times = [self._queued_time(p) for p in files]
        rejected = sum(1 for p in self.rejected_dir.iterdir() if p.is_file()) if self.rejected_dir.is_dir() else 0
        return {'pending': len(files), 'oldest_queued_at': min(times) if times else None, 'rejected': rejected,
                'dropped_total': self._read_dropped(), 'max_records': self.max_records, 'max_age_seconds': self.max_age_seconds}

    def flush(self, send, max_batch=200):
        """send(record) -> (status or None, body).  Stops at the first transient failure; never raises for send()."""
        if not self._files():
            return {'sent': 0, 'duplicates': 0, 'rejected': 0, 'deferred': 0, 'remaining': 0, 'stopped_reason': None}
        self._ensure_dirs()
        import fcntl as _fcntl
        with open(self.root / '.flush.lock', 'a+b') as lock:
            try:
                _fcntl.flock(lock.fileno(), _fcntl.LOCK_EX | _fcntl.LOCK_NB)
            except BlockingIOError:
                return {'sent': 0, 'duplicates': 0, 'rejected': 0, 'deferred': 0, 'remaining': self.count(), 'stopped_reason': 'locked'}
            sent = duplicates = rejected = deferred = 0
            reason = None
            for path, env in self.pending(max_batch):
                try:
                    status, body = send(env['record'])
                except Exception:
                    status, body = None, None
                if status in (200, 201):
                    self.remove(path)
                    sent += 1
                    if isinstance(body, dict) and body.get('status') == 'duplicate':
                        duplicates += 1
                elif status in OFFLINE_PERMANENT_REJECT_STATUSES:
                    self.reject(path, status, body)
                    rejected += 1
                else:
                    deferred, reason = 1, ('network_error' if status is None else f'http_{status}')
                    break
            return {'sent': sent, 'duplicates': duplicates, 'rejected': rejected, 'deferred': deferred,
                    'remaining': self.count(), 'stopped_reason': reason}


def _offline_spool() -> OfflineSpool:
    spool = getattr(_offline_spool, '_instance', None)
    root = _offline_spool_dir()
    if spool is None or spool.root != root:
        spool = OfflineSpool(root)
        _offline_spool._instance = spool
    return spool


def _server_tls_context(server_url: str):
    """TLS context pinned to the Screentra Cast CA (None for loopback http). Raises when https has no CA."""
    parsed = urllib.parse.urlparse(server_url)
    if parsed.scheme == 'http':
        if parsed.hostname not in ('127.0.0.1', 'localhost', '::1'):
            raise ValueError('non-loopback server URLs must use HTTPS')
        return None
    if parsed.scheme != 'https' or not parsed.hostname:
        raise ValueError('invalid server URL')
    for cafile in (os.environ.get('RIPLEY_CA_CERT', ''), str(Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt')):
        if cafile and Path(cafile).is_file():
            return ssl.create_default_context(cafile=cafile)
    raise ValueError('Screentra Cast CA certificate is unavailable')


def _cached_display_layout(cache_dir: Path, display_index: int) -> dict:
    target = cache_dir / f'assigned-layout-display-{display_index}.json'
    if display_index == 0 and not target.exists():
        target = cache_dir / 'assigned-layout.json'
    layout = _read_json_file(target, {}) if target.exists() else {}
    return layout if isinstance(layout, dict) else {}


def _active_layout_revision(cache_dir: Path, display_index: int, layout_id: str):
    """The published revision the heartbeat cached for this display, when it is for this layout."""
    try:
        display = _read_json_file(cache_dir / f'display-{display_index}.json', {})
        value = display.get('active_layout_revision')
        if display.get('active_layout_id') not in (None, '', layout_id):
            return None
        return int(value) if value is not None and int(value) >= 0 else None
    except Exception:
        return None


def _layout_with_capture_pin(layout: dict, cache_dir: Path, display_index: int) -> dict:
    """Give the cached layout's data_capture the revision pin the live player gets from the server."""
    capture = layout.get('data_capture') if isinstance(layout, dict) else None
    if isinstance(capture, dict) and capture.get('layout_revision') is None:
        revision = _active_layout_revision(cache_dir, display_index, str(layout.get('id') or ''))
        if revision is not None:
            layout = dict(layout, data_capture=dict(capture, layout_revision=revision))
    return layout


def _normalize_offline_record(payload, client_id: str, display_index: int, cache_dir: Path) -> dict:
    """Validate a submitted record and pin client, display, layout revision and schema version."""
    if not isinstance(payload, dict):
        raise ValueError('record must be an object')
    rid = payload.get('id')
    if not isinstance(rid, str) or not OfflineSpool._UUID_RE.fullmatch(rid):
        raise ValueError('id must be a UUID')
    layout_id = payload.get('layout_id')
    if not isinstance(layout_id, str) or not 1 <= len(layout_id) <= 128 or any(ord(c) < 32 for c in layout_id):
        raise ValueError('invalid layout_id')
    values = payload.get('values')
    if not isinstance(values, dict) or len(values) > 500:
        raise ValueError('values must be an object')
    record = {'id': rid, 'client_id': client_id or str(payload.get('client_id') or ''), 'display_index': display_index,
              'layout_id': layout_id, 'values': values}
    layout = _cached_display_layout(cache_dir, display_index)
    capture = layout.get('data_capture') if str(layout.get('id') or '') == layout_id and isinstance(layout.get('data_capture'), dict) else {}
    revision = payload.get('layout_revision')
    if not isinstance(revision, int) or isinstance(revision, bool) or revision < 0:
        revision = capture.get('layout_revision') if isinstance(capture.get('layout_revision'), int) else (
            _active_layout_revision(cache_dir, display_index, layout_id) if capture else None)
    if revision is not None:
        record['layout_revision'] = revision
    schema = payload.get('schema_version')
    if not isinstance(schema, int) or isinstance(schema, bool):
        schema = capture.get('schema_version') if isinstance(capture.get('schema_version'), int) else None
    if schema is not None:
        record['schema_version'] = schema
    collected = payload.get('collected_at')
    # Layouts with several destinations send every widget's value by widget id so each destination can map it.
    widget_values = payload.get('widget_values')
    if isinstance(widget_values, dict) and widget_values and len(widget_values) <= 500:
        record['widget_values'] = widget_values
    record['collected_at'] = collected if isinstance(collected, str) and len(collected) <= 64 else _iso_now()
    if payload.get('consent') is True:
        record['consent'] = True
    session = payload.get('session_id')
    if isinstance(session, str) and len(session) <= 64:
        record['session_id'] = session
    if len(OfflineSpool._json_bytes(record)) > MAX_OFFLINE_RECORD_BYTES:
        raise ValueError('record too large')
    return record


class _CapabilityCache:
    """Short-lived player capabilities per display index for the spool flush (a fresh one per flush pass)."""
    def __init__(self):
        self._tokens = {}
        self._lock = threading.Lock()

    def get(self, server_url, client_id, display_index, cache_dir, fresh=False):
        with self._lock:
            entry = self._tokens.get(display_index)
            if entry and not fresh and time.monotonic() - entry[1] < 600:
                return entry[0]
        token = _fetch_player_capability(server_url, client_id, display_index, cache_dir)
        with self._lock:
            if token:
                self._tokens[display_index] = (token, time.monotonic())
            else:
                self._tokens.pop(display_index, None)
        return token

    def forget(self, display_index):
        with self._lock:
            self._tokens.pop(display_index, None)


_SPOOL_CAPABILITIES = _CapabilityCache()


def _post_record(server_url: str, record: dict, capability: str, timeout: float):
    """POST one record; returns (status or None for a network failure, parsed body)."""
    try:
        ctx = _server_tls_context(server_url)
        req = urllib.request.Request(server_url.rstrip('/') + '/api/data/submit', data=json.dumps(record).encode('utf-8'), method='POST',
                                     headers={'Content-Type': 'application/json', 'X-SCREENTRA-PLAYER-CAPABILITY': capability})
        kw = {'timeout': timeout}
        if ctx is not None:
            kw['context'] = ctx
        with urllib.request.urlopen(req, **kw) as response:
            raw = response.read(64 * 1024 + 1)
            status = response.status
    except urllib.error.HTTPError as exc:
        try:
            raw = exc.read(64 * 1024 + 1)
        except Exception:
            raw = b''
        status = exc.code
    except Exception:
        return None, None
    try:
        body = json.loads(raw[:64 * 1024].decode('utf-8')) if raw else {}
    except Exception:
        body = raw[:2000].decode('utf-8', 'replace')
    return status, body


def _send_record(server_url: str, client_id: str, record: dict, cache_dir: Path, timeout: float = OFFLINE_SUBMIT_TIMEOUT_SECONDS, fresh: bool = False):
    """Send a record with a player capability for its display; on 401 fetch a fresh capability once."""
    index = record.get('display_index') if isinstance(record.get('display_index'), int) else 0
    capability = _SPOOL_CAPABILITIES.get(server_url, client_id, index, cache_dir, fresh=fresh)
    if not capability:
        return None, {'error': 'player capability unavailable'}
    status, body = _post_record(server_url, record, capability, timeout)
    if status == 401:
        _SPOOL_CAPABILITIES.forget(index)
        capability = _SPOOL_CAPABILITIES.get(server_url, client_id, index, cache_dir, fresh=True)
        if capability:
            status, body = _post_record(server_url, record, capability, timeout)
    return status, body


def _accept_offline_record(payload, cache_dir: Path, display_index: int):
    """Handle a form record from a page on this player.  Returns (http status, response body)."""
    client_id = _client_id_from_env() or _client_id_from_cache() or ''
    record = _normalize_offline_record(payload, client_id, display_index, cache_dir)
    spool = _offline_spool()
    server = _live_player_url()
    # Online with nothing older waiting: submit straight away so validation errors reach the form.
    if server and client_id and spool.count() == 0 and _server_reachable(server, LIVE_PROBE_TIMEOUT_SECS):
        status, body = _send_record(server, client_id, record, cache_dir, fresh=False)
        if status in (200, 201):
            return 200, body if isinstance(body, dict) else {'status': 'saved', 'id': record['id']}
        if status in OFFLINE_PERMANENT_REJECT_STATUSES:
            return status, body if isinstance(body, dict) else {'error': str(body or 'rejected')}
    result = spool.enqueue(record)
    _offline_flush_wakeup.set()
    print(f"offline spool: {result['status']} record {record['id']} (pending {result.get('pending')})", flush=True)
    return 200, {'status': 'queued', 'id': record['id'], 'pending': result.get('pending'), 'offline': True}


_offline_flush_wakeup = threading.Event()


def _offline_flush_once(cache_dir: Path) -> dict | None:
    spool = _offline_spool()
    if spool.count() == 0:
        return None
    server = _live_player_url()
    client_id = _client_id_from_env() or _client_id_from_cache() or ''
    if not server or not client_id or not _server_reachable(server, LIVE_PROBE_TIMEOUT_SECS):
        return {'stopped_reason': 'offline', 'remaining': spool.count()}
    fresh_indexes = set()

    def send(record):
        index = record.get('display_index') if isinstance(record.get('display_index'), int) else 0
        fresh = index not in fresh_indexes
        fresh_indexes.add(index)
        return _send_record(server, client_id, record, cache_dir, fresh=fresh)

    result = spool.flush(send)
    if result.get('sent') or result.get('rejected'):
        print(f"offline spool flush: {json.dumps(result, sort_keys=True)}", flush=True)
    return result


def _offline_flush_loop(cache_dir: Path) -> None:
    time.sleep(5)
    while True:
        try:
            result = _offline_flush_once(cache_dir)
            # A full batch went through: continue at once with the next batch.
            if result and result.get('sent', 0) + result.get('rejected', 0) >= 200 and result.get('remaining'):
                continue
        except Exception as exc:
            print(f'offline spool flush failed: {_bound_text(str(exc), MAX_ERROR_BYTES)}', flush=True)
        _offline_flush_wakeup.wait(OFFLINE_SPOOL_FLUSH_INTERVAL_SECONDS)
        _offline_flush_wakeup.clear()


OFFLINE_HANDOFF_HTML = r'''<!doctype html><html><head><meta charset="utf-8"><title>Saving…</title>
<style>html,body{margin:0;height:100%;background:#000;color:#94a3b8;font-family:system-ui,sans-serif}.wrap{display:grid;place-items:center;height:100%}</style>
</head><body><div class="wrap">Saving…</div><script>
(async function(){
  var raw=null;
  try{raw=new URLSearchParams(location.hash.slice(1)).get('record');}catch(_e){}
  try{history.replaceState(null,'','/offline-handoff');}catch(_e){}
  var ok=false;
  if(raw){for(var i=0;i<3&&!ok;i++){try{var r=await fetch('/api/offline/handoff',{method:'POST',headers:{'Content-Type':'application/json'},body:raw,cache:'no-store'});ok=r.ok;}catch(_e){}if(!ok)await new Promise(function(res){setTimeout(res,400);});}}
  location.replace('/cached?thanks='+(ok?'1':'0'));
})();
</script></body></html>'''


# === Cached copy of the server's player runtime =============================
# The cached page renders interactive widgets with the server's own player.js (embed mode), so offline forms look
# and validate exactly like the live ones.  The file is refreshed while the server is reachable.

PLAYER_RUNTIME_REFRESH_SECONDS = 15 * 60
MAX_PLAYER_RUNTIME_BYTES = 4 * 1024 * 1024
PLAYER_RUNTIME_MARKERS = ('function buildWidgetHTML', 'SCREENTRA_PLAYER_EMBED', 'function runInteractiveSubmit')


def _player_runtime_path(cache_dir: Path) -> Path:
    return cache_dir / 'runtime' / 'player.js'


def _refresh_player_runtime(cache_dir: Path, server_url: str | None = None) -> bool:
    server_url = server_url or _live_player_url()
    if not server_url:
        return False
    try:
        ctx = _server_tls_context(server_url)
        kw = {'timeout': 10}
        if ctx is not None:
            kw['context'] = ctx
        with urllib.request.urlopen(urllib.request.Request(server_url.rstrip('/') + '/js/player.js', method='GET'), **kw) as response:
            raw = response.read(MAX_PLAYER_RUNTIME_BYTES + 1)
        if len(raw) > MAX_PLAYER_RUNTIME_BYTES:
            return False
        text = raw.decode('utf-8')
        if not all(marker in text for marker in PLAYER_RUNTIME_MARKERS):
            return False
        target = _player_runtime_path(cache_dir)
        target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        try:
            if target.read_bytes() == raw:
                return True
        except FileNotFoundError:
            pass
        _atomic_write_bytes(target, raw)
        return True
    except Exception:
        return False


def _atomic_write_bytes(target: Path, data: bytes) -> None:
    fd, name = tempfile.mkstemp(prefix='.tmp-', dir=target.parent)
    try:
        with os.fdopen(fd, 'wb') as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        os.chmod(name, 0o644)
        os.replace(name, target)
    finally:
        try:
            os.unlink(name)
        except FileNotFoundError:
            pass


def _player_runtime_embed_js(cache_dir: Path) -> str | None:
    """The cached runtime wrapped in its own function scope so it cannot clash with the cached page's globals."""
    try:
        text = _read_real_file(_player_runtime_path(cache_dir), MAX_PLAYER_RUNTIME_BYTES).decode('utf-8')
    except Exception:
        return None
    if not all(marker in text for marker in PLAYER_RUNTIME_MARKERS):
        return None
    return 'window.SCREENTRA_PLAYER_EMBED=true;\n(function(){\n' + text + '\n})();\n'


def _player_runtime_loop(cache_dir: Path) -> None:
    time.sleep(3)
    while True:
        server = _live_player_url()
        if server and _server_reachable(server, LIVE_PROBE_TIMEOUT_SECS):
            _refresh_player_runtime(cache_dir, server)
        time.sleep(PLAYER_RUNTIME_REFRESH_SECONDS)


# === Capability hand-over without the URL ===================================
_BOOT_POST_SUPPORT = {}
BOOT_POST_MARKER = 'name="screentra-player-boot" content="post"'


def _server_supports_boot_post(server_url: str) -> bool:
    """True when the server's /player.html accepts the capability as a POSTed form field (cached 10 minutes)."""
    cached = _BOOT_POST_SUPPORT.get(server_url)
    if cached and time.monotonic() - cached[1] < 600:
        return cached[0]
    supported = False
    try:
        ctx = _server_tls_context(server_url)
        kw = {'timeout': max(LIVE_PROBE_TIMEOUT_SECS, 2.0)}
        if ctx is not None:
            kw['context'] = ctx
        with urllib.request.urlopen(urllib.request.Request(server_url.rstrip('/') + '/player.html', method='GET'), **kw) as response:
            supported = BOOT_POST_MARKER in response.read(64 * 1024).decode('utf-8', 'replace')
    except Exception:
        supported = False
    _BOOT_POST_SUPPORT[server_url] = (supported, time.monotonic())
    return supported


def _live_player_boot_post_html(server_url: str, connector: str, client_id: str | None, capability: str, renderer_url: str | None) -> str:
    """Auto-submitting form: the capability travels in the POST body and the server puts it in the page itself."""
    from html import escape as _h
    action = f'{server_url.rstrip("/")}/player.html?display={urllib.parse.quote(connector)}'
    if client_id:
        action += f'&client_id={urllib.parse.quote(client_id, safe="")}'
    fields = f'<input type="hidden" name="player_capability" value="{_h(capability, quote=True)}">'
    if renderer_url:
        fields += f'<input type="hidden" name="renderer_url" value="{_h(renderer_url, quote=True)}">'
    return (
        '<!doctype html><html><head><meta charset="utf-8"><meta name="referrer" content="no-referrer">'
        '<title>Screentra Cast Live Player</title>'
        '<style>html,body{margin:0;height:100%;background:#000;color:#94a3b8;font-family:system-ui,sans-serif;}'
        '.wrap{display:grid;place-items:center;height:100%}</style></head><body><div class="wrap">'
        f'<form id="boot" method="post" action="{_h(action, quote=True)}">{fields}</form>'
        '<div>Connecting to live player…</div></div>'
        '<script>document.getElementById("boot").submit();</script></body></html>'
    )


def _camera_public_layout(layout: dict) -> dict:
    """Remove RTSP/RTSPS source values before serving layout JSON to Chromium.

    Phase 6 (0.1.12): servers no longer store camera URLs in layouts; this only protects a layout cached from an
    older server until the next refresh.
    """
    if not isinstance(layout, dict):
        return {}
    public = dict(layout)
    widgets = []
    for item in layout.get('widgets', []):
        if not isinstance(item, dict):
            widgets.append(item)
            continue
        widget = dict(item)
        props = widget.get('props')
        widget_type = str(widget.get('widget_type') or widget.get('type') or '').lower().replace('_', '-')
        addon_type = widget.get('_addon_type')
        if widget_type == 'camera' or addon_type == 'rtsp-stream' or (isinstance(props, dict) and props.get('_addon_type') == 'rtsp-stream'):
            if isinstance(props, dict):
                props = dict(props)
                props.pop('stream_url', None)
                props.pop('rtsp_password', None)
                props.pop('rtsp_url', None)
                props.pop('rtsp_username', None)
                widget['props'] = props
            widget.pop('stream_url', None)
        widgets.append(widget)
    public['widgets'] = widgets
    return public


_LEGACY_ADDON_CHANNELS = {
    '/api/weather/forecast': '/api/addons/screentra.weather/public/forecast',
    '/api/traffic/events': '/api/addons/screentra.traffic/public/events',
}
WEATHER_STALE_REASON = 'NOAA/NWS provider unavailable; showing cached weather'


def _legacy_channel_query(path: str, query: str) -> str:
    """The old routes' parameters as the channel takes them (weather: 4 decimals; traffic: radius 1-100)."""
    params = urllib.parse.parse_qs(query or '', keep_blank_values=False)
    lat, lon = float(params['lat'][0]), float(params['lon'][0])
    if not (math.isfinite(lat) and math.isfinite(lon) and -90 <= lat <= 90 and -180 <= lon <= 180):
        raise ValueError('coordinates out of range')
    if path == '/api/weather/forecast':
        return urllib.parse.urlencode({'lat': f'{lat:.4f}', 'lon': f'{lon:.4f}'})
    try:
        radius = float(params.get('radius_miles', ['25'])[0])
    except ValueError:
        radius = 25.0
    radius = max(1.0, min(100.0, radius if math.isfinite(radius) else 25.0))
    num = lambda v: str(int(v)) if float(v).is_integer() and abs(v) < 1e15 else repr(v)
    return urllib.parse.urlencode({'lat': num(lat), 'lon': num(lon), 'radius_miles': num(radius)})


def _unwrap_channel_answer(channel: str, body: bytes) -> bytes:
    """`{"payload": …, "stale": …}` -> the payload; a stale forecast is marked like the core did."""
    try:
        answer = json.loads(body)
    except ValueError:
        return body
    if not isinstance(answer, dict) or 'payload' not in answer:
        return body
    payload = answer['payload']
    if channel.endswith('/forecast') and answer.get('stale') and isinstance(payload, dict) and isinstance(payload.get('weather_meta'), dict):
        payload['weather_meta']['stale'] = True
        payload['weather_meta']['stale_reason'] = WEATHER_STALE_REASON
    return json.dumps(payload).encode()


LIVE_DATA_CACHE_DIRNAME = 'live-data-cache'
LIVE_DATA_CACHE_MAX_AGE_SECONDS = 14 * 24 * 3600
# Bundled weather/traffic channels declare cache_s, so players may reuse the last answer.
_DEFAULT_PLAYER_CACHE = {
    '/api/weather/forecast': 'cacheable',
    '/api/traffic/events': 'cacheable',
}
_ADDON_PUBLIC_DESCRIPTORS = {
    '/api/weather/forecast': ('screentra.weather', 'forecast'),
    '/api/traffic/events': ('screentra.traffic', 'events'),
}


def _player_cache_policy_path(cache_dir: Path) -> Path:
    return Path(cache_dir) / LIVE_DATA_CACHE_DIRNAME / 'player-cache-policy.json'


def _read_player_cache_policies(cache_dir: Path) -> dict:
    try:
        data = json.loads(_read_real_file(_player_cache_policy_path(cache_dir), 16 * 1024))
        return data if isinstance(data, dict) else {}
    except Exception:
        return {}


def _write_player_cache_policy(cache_dir: Path, path: str, policy: str) -> None:
    if policy not in ('cacheable', 'live-only'):
        return
    try:
        target = _player_cache_policy_path(cache_dir)
        if not _ensure_real_directory(target.parent, create=True):
            return
        policies = _read_player_cache_policies(cache_dir)
        policies[path] = policy
        _atomic_write_text(target, json.dumps(policies))
    except Exception:
        pass


def _player_cache_from_descriptor(descriptor: dict, channel: str) -> str:
    if not isinstance(descriptor, dict):
        return ''
    channels = descriptor.get('channels') if isinstance(descriptor.get('channels'), list) else []
    for item in channels:
        if isinstance(item, dict) and item.get('name') == channel:
            value = item.get('player_cache') or descriptor.get('player_cache') or ''
            return value if value in ('cacheable', 'live-only') else ''
    value = descriptor.get('player_cache') or ''
    return value if value in ('cacheable', 'live-only') else ''


def _refresh_player_cache_policy(path: str, cache_dir: Path) -> None:
    """Best-effort: remember the add-on's player_cache from its public descriptor."""
    mapping = _ADDON_PUBLIC_DESCRIPTORS.get(path)
    if mapping is None:
        return
    addon_id, channel = mapping
    server = _live_player_url()
    if not server:
        return
    parsed = urllib.parse.urlparse(server)
    if parsed.scheme not in ('http', 'https') or not parsed.hostname:
        return
    endpoint = server.rstrip('/') + '/api/addons/' + urllib.parse.quote(addon_id) + '/public'
    headers = {'Cache-Control': 'no-cache'}
    token = _client_auth_token(cache_dir)
    if token:
        headers['X-SCREENTRA-CLIENT-TOKEN'] = token
    request = urllib.request.Request(endpoint, headers=headers, method='GET')
    context = None
    if parsed.scheme == 'https':
        for cafile in (
            os.environ.get('RIPLEY_CA_CERT', ''),
            str(Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt'),
        ):
            if cafile and Path(cafile).exists():
                try:
                    context = ssl.create_default_context(cafile=cafile)
                    break
                except Exception:
                    context = None
        if context is None:
            return
    try:
        with urllib.request.urlopen(request, timeout=10, context=context) as response:
            body = response.read(64 * 1024 + 1)
            if len(body) > 64 * 1024:
                return
            descriptor = json.loads(body.decode('utf-8'))
    except Exception:
        return
    policy = _player_cache_from_descriptor(descriptor, channel)
    if policy:
        _write_player_cache_policy(cache_dir, path, policy)


def _player_cache_policy(path: str, cache_dir: Path) -> str:
    remembered = _read_player_cache_policies(cache_dir).get(path)
    if remembered in ('cacheable', 'live-only'):
        return remembered
    return _DEFAULT_PLAYER_CACHE.get(path, '')


def _live_data_cache_key(path: str, query: str) -> str:
    """Weather/traffic answers are keyed on the canonical channel query, so the warm-up thread and the
    cached page share an entry even when they format the coordinates differently."""
    if path in _LEGACY_ADDON_CHANNELS:
        try:
            return f'{path}?{_legacy_channel_query(path, query)}'
        except Exception:
            pass
    return f'{path}?{query or ""}'


def _live_data_cache_file(cache_dir: Path, path: str, query: str) -> Path:
    key = hashlib.sha256(_live_data_cache_key(path, query).encode()).hexdigest()
    return Path(cache_dir) / LIVE_DATA_CACHE_DIRNAME / f'{key}.json'


def _store_live_data(cache_dir: Path, path: str, query: str, content_type: str, body: bytes) -> None:
    """Offline-first (0.1.13): remember the last successful weather/traffic/calendar answer on disk."""
    try:
        target = _live_data_cache_file(cache_dir, path, query)
        if not _ensure_real_directory(target.parent, create=True):
            return
        record = {'saved_at': time.time(), 'content_type': content_type, 'body': body.decode('utf-8')}
        _atomic_write_text(target, json.dumps(record))
    except Exception:
        pass


def _mark_offline_payload(path: str, body: bytes, saved_at: float, live_only: bool = False) -> bytes:
    """Tag a cached answer so widgets can show a subtle "last updated" note instead of an error."""
    try:
        data = json.loads(body)
    except ValueError:
        return body
    stamp = _dt.fromtimestamp(saved_at, _tz.utc).isoformat()
    if isinstance(data, dict):
        data['offline_cache'] = {'cached': True, 'saved_at': stamp}
        if live_only:
            data['offline_cache']['stale_marker'] = True
            data['stale'] = True
            data['stale_marker'] = 'Live data unavailable; showing last update'
        if path == '/api/weather/forecast':
            meta = data.get('weather_meta') if isinstance(data.get('weather_meta'), dict) else {}
            meta = dict(meta, stale=True, stale_reason='Server unreachable; showing last update', last_updated=stamp)
            data['weather_meta'] = meta
    return json.dumps(data).encode()


def _cached_live_data(cache_dir: Path, path: str, query: str, live_only: bool = False):
    try:
        target = _live_data_cache_file(cache_dir, path, query)
        record = json.loads(_read_real_file(target, MAX_DATA_PROXY_BYTES * 2))
        saved_at = float(record.get('saved_at') or 0)
        if time.time() - saved_at > LIVE_DATA_CACHE_MAX_AGE_SECONDS:
            return None
        body = str(record.get('body') or '').encode('utf-8')
        return 200, record.get('content_type') or 'application/json', _mark_offline_payload(path, body, saved_at, live_only=live_only)
    except Exception:
        return None


def _proxy_live_data_request_cached(path: str, query: str, cache_dir: Path):
    """Live answer when the server answers; otherwise the last good answer from disk (offline-first).

    cacheable (weather/traffic default): reuse the last good answer while the server is down.
    live-only: never silently serve that cache; a reused answer carries a visible stale marker.
    An older server that omits player_cache keeps the previous cacheable weather/traffic fallback.
    """
    try:
        live = _proxy_live_data_request(path, query, cache_dir)
    except Exception:
        live = None
    policy = _player_cache_policy(path, cache_dir)
    if live is not None and live[0] == 200:
        if policy != 'live-only':
            _store_live_data(cache_dir, path, query, live[1], live[2])
        try:
            _refresh_player_cache_policy(path, cache_dir)
        except Exception:
            pass
        return live
    if live is not None and live[0] == 400:
        return live
    if policy == 'live-only':
        cached = _cached_live_data(cache_dir, path, query, live_only=True)
        if cached is not None:
            return cached
        return live
    cached = _cached_live_data(cache_dir, path, query)
    return cached if cached is not None else live


LIVE_DATA_WARM_INTERVAL_SECONDS = 60


def _js_number(value) -> str:
    v = float(value)
    return str(int(v)) if v.is_integer() and abs(v) < 1e15 else repr(v)


def _live_data_warm_requests(cache_dir: Path) -> list:
    """The weather/traffic requests the cached page would make for the layouts assigned to this client.

    While the server is up the kiosk shows the live player straight from the server, so the renderer never
    sees those requests; warming them here means the cached page has data the moment the server goes away."""
    requests = []
    seen = set()

    def visit(node, depth=0):
        if depth > 8:
            return
        if isinstance(node, list):
            for item in node[:500]:
                visit(item, depth + 1)
            return
        if not isinstance(node, dict):
            return
        kind = str(node.get('widget_type') or node.get('type') or '').lower()
        props = node.get('props') if isinstance(node.get('props'), dict) else None
        if props is not None and ('weather' in kind or 'traffic' in kind):
            try:
                lat, lon = float(props.get('lat') or 0), float(props.get('lon') or 0)
            except (TypeError, ValueError):
                lat = lon = 0.0
            if lat and lon and math.isfinite(lat) and math.isfinite(lon):
                if 'weather' in kind:
                    req = ('/api/weather/forecast', urllib.parse.urlencode({'lat': _js_number(lat), 'lon': _js_number(lon)}))
                else:
                    try:
                        radius = float(props.get('radius_miles') or 25)
                    except (TypeError, ValueError):
                        radius = 25.0
                    radius = max(1.0, min(100.0, radius if math.isfinite(radius) and radius else 25.0))
                    req = ('/api/traffic/events', urllib.parse.urlencode({'lat': _js_number(lat), 'lon': _js_number(lon), 'radius_miles': _js_number(radius)}))
                if req not in seen:
                    seen.add(req)
                    requests.append(req)
        for value in node.values():
            if isinstance(value, (list, dict)):
                visit(value, depth + 1)

    try:
        files = sorted(Path(cache_dir).glob('assigned-layout*.json'))[:16]
    except Exception:
        files = []
    for f in files:
        try:
            visit(json.loads(_read_real_file(f, 4 * 1024 * 1024)))
        except Exception:
            continue
    return requests[:32]


def _warm_live_data_cache_once(cache_dir: Path) -> int:
    live_url = _live_player_url()
    if not live_url or not _server_reachable(live_url, LIVE_PROBE_TIMEOUT_SECS):
        return 0
    stored = 0
    for path, query in _live_data_warm_requests(cache_dir):
        try:
            live = _proxy_live_data_request(path, query, cache_dir)
        except Exception:
            continue
        if live is not None and live[0] == 200:
            _store_live_data(cache_dir, path, query, live[1], live[2])
            stored += 1
    return stored


def _live_data_warm_loop(cache_dir: Path) -> None:
    time.sleep(15)
    while True:
        try:
            _warm_live_data_cache_once(cache_dir)
        except Exception:
            pass
        time.sleep(LIVE_DATA_WARM_INTERVAL_SECONDS)


def _proxy_live_data_request(path: str, query: str, cache_dir: Path):
    """Proxy safe live data APIs through the local renderer.

    RTSP layouts intentionally stay on the local cached renderer so the
    renderer can access the protected stream URL.  That renderer must still
    provide the server-backed weather and calendar APIs; relative browser
    fetches otherwise hit port 3900, where those routes do not exist.
    """
    if path not in ('/api/weather/forecast', '/api/ics-proxy', '/api/traffic/events'):
        return None
    # Phase 6 (0.1.12): the server's weather/traffic compatibility routes are gone; ask the add-ons' public
    # channels and answer the cached renderer in the old shape.
    addon_channel = _LEGACY_ADDON_CHANNELS.get(path)
    if addon_channel is not None:
        try:
            query = _legacy_channel_query(path, query)
        except ValueError:
            return 400, 'application/json', json.dumps({'error': 'invalid request'}).encode()
        path = addon_channel
    server = _live_player_url()
    if not server:
        return None
    parsed = urllib.parse.urlparse(server)
    if parsed.scheme not in ('http', 'https') or not parsed.hostname:
        return None
    endpoint = server.rstrip('/') + path
    if query:
        endpoint += '?' + query
    headers = {'Cache-Control': 'no-cache'}
    token = _client_auth_token(cache_dir)
    if token:
        headers['X-SCREENTRA-CLIENT-TOKEN'] = token
    request = urllib.request.Request(endpoint, headers=headers, method='GET')
    context = None
    if parsed.scheme == 'https':
        for cafile in (
            os.environ.get('RIPLEY_CA_CERT', ''),
            str(Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt'),
        ):
            if cafile and Path(cafile).exists():
                try:
                    context = ssl.create_default_context(cafile=cafile)
                    break
                except Exception:
                    context = None
        if context is None:
            return None
    with urllib.request.urlopen(request, timeout=20, context=context) as response:
        body = response.read(MAX_DATA_PROXY_BYTES + 1)
        if len(body) > MAX_DATA_PROXY_BYTES:
            raise ValueError('proxied data response exceeds its size limit')
        content_type = response.headers.get('Content-Type', 'application/octet-stream')
        if addon_channel is not None:
            return response.status, 'application/json', _unwrap_channel_answer(addon_channel, body)
        return response.status, content_type, body


SYNCED_FONT_FILENAME_RE = __import__('re').compile(r'^[A-Za-z0-9_-]{1,96}-[0-9]{3}\.woff2$')
SYNCED_FONT_FAMILY_RE = __import__('re').compile(r'^[A-Za-z0-9 _-]{1,96}$')


def _synced_fonts(cache_dir: Path) -> list:
    """Fonts the heartbeat mirrored from the server (fonts/manifest.json), validated for use in CSS."""
    try:
        manifest = json.loads(_read_real_file(Path(cache_dir) / 'fonts' / 'manifest.json', 512 * 1024))
    except Exception:
        return []
    out = []
    for item in (manifest.get('fonts') or [])[:200]:
        if not isinstance(item, dict):
            continue
        filename, family = str(item.get('filename') or ''), str(item.get('family') or '')
        try:
            weight = int(item.get('weight') or 400)
        except (TypeError, ValueError):
            continue
        if SYNCED_FONT_FILENAME_RE.match(filename) and SYNCED_FONT_FAMILY_RE.match(family) and 100 <= weight <= 900:
            out.append({'family': family, 'weight': weight, 'filename': filename})
    return out


def _synced_font_css(cache_dir: Path) -> str:
    return ''.join(
        "@font-face{font-family:'%s';font-style:normal;font-weight:%d;font-display:swap;src:url('/assets/synced-fonts/%s') format('woff2')}"
        % (f['family'], f['weight'], f['filename']) for f in _synced_fonts(cache_dir))


def _cached_icon_path(cache_dir: Path, path: str) -> Path:
    return Path(cache_dir) / 'icon-cache' / (hashlib.sha256(path.encode()).hexdigest() + '.svg')


def _proxy_weather_icon_asset_cached(path: str, cache_dir: Path):
    """Weather icons: live from the server when it answers, else the copy saved last time (offline-first)."""
    try:
        live = _proxy_weather_icon_asset(path, cache_dir)
    except Exception:
        live = None
    target = _cached_icon_path(cache_dir, path)
    if live is not None and live[0] == 200:
        try:
            if _ensure_real_directory(target.parent, create=True):
                _atomic_write_text(target, live[2].decode('utf-8'), 0o644)
        except Exception:
            pass
        return live
    try:
        return 200, 'image/svg+xml', _read_real_file(target, 512 * 1024)
    except Exception:
        return live


def _proxy_weather_icon_asset(path: str, cache_dir: Path):
    """Proxy only the vendored weather icon assets needed by offline playback."""
    prefix = '/assets/weather/meteocons/'
    if not path.startswith(prefix):
        return None
    relative = path[len(prefix):]
    parts = relative.split('/')
    if len(parts) != 2 or parts[0] not in ('fill', 'fill-static') or not parts[1].endswith('.svg'):
        return None
    slug = parts[1][:-4]
    if slug not in WEATHER_ICON_SLUGS:
        return None
    server = _live_player_url()
    if not server:
        return None
    parsed = urllib.parse.urlparse(server)
    if parsed.scheme not in ('http', 'https') or not parsed.hostname:
        return None
    request = urllib.request.Request(server.rstrip('/') + path, headers={'Cache-Control': 'no-cache'}, method='GET')
    context = None
    if parsed.scheme == 'https':
        for cafile in (
            os.environ.get('RIPLEY_CA_CERT', ''),
            str(Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt'),
        ):
            if cafile and Path(cafile).exists():
                try:
                    context = ssl.create_default_context(cafile=cafile)
                    break
                except Exception:
                    context = None
        if context is None:
            return None
    with urllib.request.urlopen(request, timeout=10, context=context) as response:
        body = response.read(256 * 1024 + 1)
        if len(body) > 256 * 1024:
            raise ValueError('weather icon asset exceeds its size limit')
        return response.status, response.headers.get('Content-Type', 'image/svg+xml'), body


class Handler(BaseHTTPRequestHandler):
    cache_dir = Path.home() / '.local/share/screentra-client/cache'

    def do_POST(self):
        path = unquote(self.path.split('?', 1)[0])
        if not LOCAL_ADMIN_ENABLED and (path == '/login' or path == '/login.html' or path.startswith('/api/admin')):
            return self.send_text(404, 'not found')
        if not _csrf_allows_mutation(self.headers):
            return self.send_text(403, json.dumps({'error': 'cross-origin mutation blocked'}), 'application/json')
        try:
            body = _request_body(self)
        except OverflowError:
            return self.send_text(413, json.dumps({'error': 'request body too large'}), 'application/json')
        except ValueError as exc:
            return self.send_text(400, json.dumps({'error': str(exc)}), 'application/json')
        if _mutation_requires_auth(path) and not _session_user(self.headers.get('Cookie', '')):
            return self.send_text(401, json.dumps({'error': 'auth required', **_auth_source()}), 'application/json')
        if path in ('/api/data/submit', '/api/offline/handoff'):
            # Form records from the cached page or handed over by the live page while the server was unreachable.
            try:
                payload = json.loads(body) if body and body.strip() else None
                status, response = _accept_offline_record(payload, self.cache_dir, int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0')))
            except ValueError as exc:
                return self.send_text(400, json.dumps({'error': _bound_text(str(exc), MAX_ERROR_BYTES)}), 'application/json')
            except OSError as exc:
                print(f'offline spool write failed: {_bound_text(str(exc), MAX_ERROR_BYTES)}', flush=True)
                return self.send_text(507, json.dumps({'error': 'This device could not store the form. Please try again.'}), 'application/json')
            return self.send_text(status, json.dumps(response), 'application/json')
        if path == '/api/emergency-painted':
            try:
                payload = json.loads(body) if body and body.strip() else {}
            except Exception:
                return self.send_text(400, json.dumps({'error': 'invalid json'}), 'application/json')
            result = _post_emergency_ack(self.cache_dir, payload if isinstance(payload, dict) else {})
            return self.send_text(200 if result.get('ok') else 502, json.dumps(result), 'application/json')
        if path == '/api/admin/auth/login':
            try:
                payload = _parse_request_json(body) if body and body.strip() else {}
                _require_request_fields(payload, {'username', 'password'})
                username, password = _validate_login_payload(payload)
                ok, info = _check_login(username, password)
                if not ok:
                    return self.send_text(401, json.dumps({'ok': False, **info}), 'application/json')
                token = _make_session(info.get('username') or username, info.get('source') or 'fallback_default')
                data = json.dumps({'ok': True, **info}).encode()
                self.send_response(200)
                self.send_header('Content-Type', 'application/json')
                self.send_header('Content-Length', str(len(data)))
                self.send_header('Cache-Control', 'no-store')
                self.send_header('Set-Cookie', 'ripley_admin_session=' + token + '; Path=/; HttpOnly; SameSite=Lax; Max-Age=43200')
                self.end_headers(); self.wfile.write(data); return
            except Exception as e:
                return self.send_text(400, json.dumps({'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES)}), 'application/json')
        if path == '/api/admin/auth/logout':
            data = json.dumps({'ok': True}).encode()
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(data)))
            self.send_header('Cache-Control', 'no-store')
            self.send_header('Set-Cookie', 'ripley_admin_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0')
            self.end_headers(); self.wfile.write(data); return
        if _admin_requires_auth(path) and not _session_user(self.headers.get('Cookie', '')):
            return self.send_text(401, json.dumps({'error': 'auth required', **_auth_source()}), 'application/json')
        if path == '/api/touchscreen/select':
            try:
                payload = _parse_request_json(body)
                _require_request_fields(payload, {'path'})
                selected = payload.get('path')
                _validate_touch_device_path(selected)
                _ensure_real_directory(Handler.cache_dir, create=True)
                _atomic_write_text(Handler.cache_dir / 'touch-device.json', json.dumps({'path': selected}))
                # Tell the actor to restart the kiosk so the choice takes effect
                try:
                    pending = Handler.cache_dir.parent / 'pending-command.json'
                    _atomic_write_text(pending, json.dumps({
                        'action': 'restart_kiosk_display',
                        'args': {'display_index': int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0')), 'reason': 'touch-device-change'},
                        'queued_at': datetime.utcnow().isoformat() + 'Z',
                    }))
                except Exception:
                    pass
                return self.send_text(200, json.dumps({'saved': True, 'path': selected}), 'application/json')
            except Exception as e:
                return self.send_text(500, json.dumps({'error': _bound_text(str(e), MAX_ERROR_BYTES)}), 'application/json')
        if path == '/api/touch-calibration.json':
            try:
                data = _parse_request_json(body) if body and body.strip() else {}
                data.setdefault('received_at', _iso_now())
                # Tag per-display calibration results so the heartbeat
                # can attribute intermittent failures to a specific
                # screen when there are multiple on the same box.
                data.setdefault('display_index', int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0')))
                calib_path = Handler.cache_dir / 'touch-calibration.json'
                _ensure_real_directory(calib_path.parent, create=True)
                history = []
                if calib_path.exists():
                    try:
                        history = _read_json_file(calib_path, [])
                        if not isinstance(history, list):
                            history = [history]
                    except Exception:
                        history = []
                history.append(data)
                history = history[-5:]   # rolling window of last 5 runs
                _atomic_write_text(calib_path, json.dumps(history, indent=2))
                return self.send_text(200, json.dumps({'ok': True, 'history_size': len(history)}), 'application/json')
            except Exception as e:
                return self.send_text(400, json.dumps({'error': _bound_text(str(e), MAX_ERROR_BYTES)}), 'application/json')
        if path == '/api/admin/ca/refresh':
            return self.send_text(200, json.dumps(_refresh_ca_from_server()), 'application/json')
        if path == '/api/admin/device/reboot':
            try:
                payload = _parse_request_json(body) if body and body.strip() else {}
                _require_request_fields(payload, {'confirm'})
                result = _reboot_device(bool(payload.get('confirm')))
            except Exception as e:
                return self.send_text(400, json.dumps({'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES)}), 'application/json')
            return self.send_text(200 if result.get('ok') else 400, json.dumps(result), 'application/json')
        if path == '/api/admin/display-count':
            try:
                payload = _parse_request_json(body) if body and body.strip() else {}
                _require_request_fields(payload, {'max_displays'})
                value = payload.get('max_displays')
                result = _write_display_count(None if value in (None, '', 'auto') else int(value))
                return self.send_text(200, json.dumps(result), 'application/json')
            except Exception as e:
                return self.send_text(400, json.dumps({'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES)}), 'application/json')
        if path == '/api/admin/touch-binding':
            try:
                payload = _parse_request_json(body) if body and body.strip() else {}
                _require_request_fields(payload, {
                    'device_path', 'path', 'device_name', 'target_display_indexes',
                    'display_indexes', 'display_index', 'allow_joined_displays', 'requested_by',
                })
                result = _write_touch_binding(payload)
                return self.send_text(200, json.dumps(result), 'application/json')
            except Exception as e:
                return self.send_text(400, json.dumps({'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES)}), 'application/json')
        if path == '/api/admin/client-backup':
            result = _create_client_software_backup()
            return self.send_text(200 if result.get('ok') else 500, json.dumps(result), 'application/json')
        if path == '/api/admin/services/restart':
            r = _safe_run(['systemctl', '--user', 'restart', 'screentra-client-heartbeat.service', 'screentra-client-actor.service'], timeout=8)
            return self.send_text(200, json.dumps({'ok': r.get('ok'), 'restart': r}), 'application/json')
        # GET /api/client-config.json — current cached config (heartbeat's view of server state)
        if path == '/api/client-config.json':
            cfg_path = Handler.cache_dir / 'client-config.json'
            try:
                data = _read_json_file(cfg_path, {})
                return self.send_text(200, json.dumps(data), 'application/json')
            except Exception:
                return self.send_text(404, json.dumps({'error': 'no config yet'}), 'application/json')
        # POST /api/client-config.json — save theme (or other fields) to local config.
        # Heartbeat reads this on next cycle and sends it to the server.
        if method == 'POST' and path == '/api/client-config.json':
            try:
                payload = _parse_request_json(body) if body and body.strip() else {}
            except Exception:
                return self.send_text(400, json.dumps({'ok': False, 'error': 'invalid json'}), 'application/json')
            cfg_path = Handler.cache_dir / 'client-config.json'
            try:
                try:
                    data = _read_json_file(cfg_path, {})
                except Exception:
                    data = {}
                for k in ['theme']:
                    if k in payload:
                        data[k] = payload[k]
                _ensure_real_directory(cfg_path.parent, create=True)
                _atomic_write_text(cfg_path, json.dumps(data, indent=2))
                return self.send_text(200, json.dumps({'ok': True}), 'application/json')
            except Exception as e:
                return self.send_text(500, json.dumps({'ok': False, 'error': _bound_text(str(e), MAX_ERROR_BYTES)}), 'application/json')
        return self.send_text(404, json.dumps({'error': 'not found'}), 'application/json')
    def log_message(self, fmt, *args):
        pass
    def _serve_media_cache(self, path):
        digest = path[len('/media-cache/'):]
        if _prefetch is None or _prefetch.parse_sha256(digest) is None:
            return self.send_text(404, 'not found')
        digest = _prefetch.parse_sha256(digest)
        target = _prefetch.cached_file_for_url('/media/by-hash/' + digest, self.cache_dir)
        if target is None:
            server = _live_player_url()
            if server:
                self.send_response(302)
                self.send_header('Location', server.rstrip('/') + '/media/by-hash/' + digest)
                self.send_header('Cache-Control', 'no-store')
                self.end_headers()
                return
            return self.send_text(404, 'not found')
        try:
            size = target.stat().st_size
        except OSError:
            return self.send_text(404, 'not found')
        if size > MAX_MEDIA_CACHE_BYTES:
            return self.send_text(413, 'asset too large')
        start = 0
        end = size - 1 if size else 0
        status = 200
        range_header = self.headers.get('Range')
        if range_header and range_header.startswith('bytes=') and size:
            spec = range_header.split('=', 1)[1]
            left, _, right = spec.partition('-')
            try:
                if left:
                    start = int(left)
                    end = int(right) if right else size - 1
                elif right:
                    suffix = int(right)
                    start = max(0, size - suffix)
                    end = size - 1
            except ValueError:
                start, end = 0, size - 1
            if start >= size or start < 0 or end < start:
                self.send_response(416)
                self.send_header('Content-Range', 'bytes */%d' % size)
                self.end_headers()
                return
            end = min(end, size - 1)
            status = 206
        length = 0 if size == 0 else (end - start + 1)
        mime = mimetypes.guess_type(str(target))[0] or 'application/octet-stream'
        index = _prefetch._read_json(_prefetch.index_path(_prefetch.media_cache_dir(self.cache_dir)), {})
        if isinstance(index, dict):
            for asset in index.get('assets') or []:
                if isinstance(asset, dict) and asset.get('sha256') == digest and asset.get('mime'):
                    mime = str(asset.get('mime'))
                    break
        self.send_response(status)
        self.send_header('Content-Type', mime)
        self.send_header('Content-Length', str(length))
        self.send_header('Accept-Ranges', 'bytes')
        self.send_header('Cache-Control', 'public, max-age=31536000, immutable')
        self.send_header('ETag', '"%s"' % digest)
        if status == 206:
            self.send_header('Content-Range', 'bytes %d-%d/%d' % (start, end, size))
        self.end_headers()
        with open(target, 'rb') as handle:
            handle.seek(start)
            remaining = length
            while remaining > 0:
                chunk = handle.read(min(64 * 1024, remaining))
                if not chunk:
                    break
                self.wfile.write(chunk)
                remaining -= len(chunk)
        return
    def send_text(self, status, text, ctype='text/plain'):
        data = text.encode()
        self.send_response(status)
        self.send_header('Content-Type', ctype)
        self.send_header('Content-Length', str(len(data)))
        self.send_header('Cache-Control', 'no-store')
        self.end_headers()
        self.wfile.write(data)
    def _cached_player_html(self) -> str:
        display_index = int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0'))
        html = PLAYER_HTML.replace('<title>Screentra Cast Cached Player</title>', f'<title>Screentra Cast Display {display_index}</title>')
        html = html.replace('__SCREENTRA_SERVER_URL__', json.dumps(_live_player_url() or ''))
        html = html.replace('__SCREENTRA_CLIENT_ID__', json.dumps(_client_id_from_env() or _client_id_from_cache() or '').replace('<', '\\u003c'))
        media_index = {}
        if _prefetch is not None:
            try:
                media_index = _prefetch.media_index_for_renderer(self.cache_dir)
            except Exception:
                media_index = {}
        html = html.replace('__SCREENTRA_MEDIA_INDEX__', json.dumps(media_index).replace('<', '\\u003c'))
        synced = _synced_fonts(self.cache_dir)
        html = html.replace('</head>', '<style id="synced-fonts">' + _synced_font_css(self.cache_dir) + '</style><script>window.__SYNCED_FONT_FAMILIES=' + json.dumps(sorted({f['family'] for f in synced})).replace('<', '\\u003c') + ';</script></head>', 1)
        if _emergency is not None:
            html = html.replace('</body>', '<script>' + _emergency.overlay_script() + '</script></body>', 1)
        return html

    def do_GET(self):
        path = unquote(self.path.split('?',1)[0])
        if not LOCAL_ADMIN_ENABLED and (path == '/login' or path == '/login.html' or path == '/admin.html' or path.startswith('/api/admin')):
            return self.send_text(404, 'not found')
        if path == '/camera-stream.mjpeg':
            # Phase 6 (0.1.12): the local ffmpeg relay is gone; camera widgets are screentra.camera add-on widgets
            # and play in the live server player.
            return self.send_text(410, 'camera stream removed; cameras play in the live player (screentra.camera)')
        if path.startswith('/media-cache/'):
            return self._serve_media_cache(path)
        if path.startswith('/assets/synced-fonts/'):
            name = path[len('/assets/synced-fonts/'):]
            if not SYNCED_FONT_FILENAME_RE.match(name) or name not in {f['filename'] for f in _synced_fonts(self.cache_dir)}:
                return self.send_text(404, 'font not found')
            try:
                data = _read_real_file(Path(self.cache_dir) / 'fonts' / name, 8 * 1024 * 1024)
            except Exception:
                return self.send_text(404, 'font not found')
            self.send_response(200)
            self.send_header('Content-Type', 'font/woff2')
            self.send_header('Content-Length', str(len(data)))
            self.send_header('Cache-Control', 'no-cache')
            self.end_headers()
            self.wfile.write(data)
            return
        if path.startswith('/assets/weather/meteocons/'):
            try:
                proxied = _proxy_weather_icon_asset_cached(path, self.cache_dir)
                if proxied is None:
                    return self.send_text(404, 'weather icon not found')
                status, content_type, data = proxied
                self.send_response(status)
                self.send_header('Content-Type', content_type)
                self.send_header('Content-Length', str(len(data)))
                self.send_header('Cache-Control', 'public, max-age=86400')
                self.end_headers()
                self.wfile.write(data)
                return
            except Exception:
                return self.send_text(502, 'weather icon unavailable')
        if path in ('/api/weather/forecast', '/api/ics-proxy', '/api/traffic/events'):
            try:
                query = urllib.parse.urlparse(self.path).query
                proxied = _proxy_live_data_request_cached(path, query, self.cache_dir)
                if proxied is None:
                    return self.send_text(503, json.dumps({'error': 'live server unavailable'}), 'application/json')
                status, content_type, data = proxied
                self.send_response(status)
                self.send_header('Content-Type', content_type)
                self.send_header('Content-Length', str(len(data)))
                self.send_header('Cache-Control', 'no-store')
                self.end_headers()
                self.wfile.write(data)
                return
            except Exception:
                return self.send_text(502, json.dumps({'error': 'live data proxy failed'}), 'application/json')
        if path in ('/login', '/login.html'):
            return self.send_text(200, _admin_login_html(), 'text/html; charset=utf-8')
        if path == '/api/admin/auth/status':
            return self.send_text(200, json.dumps(_admin_auth_payload(self)), 'application/json')
        if _admin_requires_auth(path) and not _session_user(self.headers.get('Cookie', '')):
            if path.startswith('/api/'):
                return self.send_text(401, json.dumps({'error': 'auth required', **_auth_source()}), 'application/json')
            return self.send_text(200, _admin_login_html(), 'text/html; charset=utf-8')
        if os.environ.get('RIPLEY_ADMIN_MODE', '').lower() in ('1', 'true', 'yes') and path in ('/', '/admin.html'):
            return self.send_text(200, ADMIN_HTML, 'text/html; charset=utf-8')
        # GET /api/client-config.json — current cached heartbeat config (layout + theme)
        if path == '/api/client-config.json':
            cfg_path = Handler.cache_dir / 'client-config.json'
            try:
                data = _read_json_file(cfg_path, {})
                return self.send_text(200, json.dumps(data), 'application/json')
            except Exception:
                return self.send_text(404, json.dumps({'error': 'no config yet'}), 'application/json')
        if path == '/offline-handoff':
            return self.send_text(200, OFFLINE_HANDOFF_HTML, 'text/html; charset=utf-8')
        if path == '/api/offline/status':
            return self.send_text(200, json.dumps(_offline_spool().stats()), 'application/json')
        if path == '/assets/runtime/player-embed.js':
            embed = _player_runtime_embed_js(self.cache_dir)
            if embed is None:
                return self.send_text(404, '/* no cached player runtime */', 'application/javascript; charset=utf-8')
            return self.send_text(200, embed, 'application/javascript; charset=utf-8')
        if path == '/cached':
            return self.send_text(200, self._cached_player_html(), 'text/html; charset=utf-8')
        if path in ('/', '/player.html'):
            if _is_unadopted():
                return self.send_text(200, _waiting_for_adoption_html(), 'text/html; charset=utf-8')
            display_index = int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0'))
            layout_target = Handler.cache_dir / f'assigned-layout-display-{display_index}.json'
            # Legacy fallback belongs to display 0 only. Other displays must not render
            # display 0's cached assignment when their own display cache is absent.
            if display_index == 0 and not layout_target.exists():
                layout_target = Handler.cache_dir / 'assigned-layout.json'

            # No assigned layout on disk for THIS display -> show the rich
            # no-layout page (touch detection, gear modal, build info, exit
            # button) instead of redirecting to the server's minimal fallback
            # card. This gives the operator everything they need to configure
            # the touchscreen + pick a layout right from the screen.
            if not layout_target.exists() and SHOW_NO_LAYOUT_SCREEN:
                try:
                    no_layout_path = Path(__file__).with_name('no-layout.html')
                    html = _read_real_file(no_layout_path, MAX_STATIC_HTML_BYTES).decode('utf-8')
                    html = html.replace('<title>Screentra Cast Player display</title>', f'<title>Screentra Cast Player display {display_index}</title>')
                    return self.send_text(200, html, 'text/html; charset=utf-8')
                except Exception:
                    pass

            # When a layout is assigned AND the configured server is reachable,
            # redirect the kiosk to live /player.html so weather/calendar/clock/
            # image widgets render with full data via the server-side iframes.
            # Server's player.html looks up the display by *connector*
            # (DP-2/DP-4/...) rather than by index, so we read the connector
            # from the heartbeat's cached client-config.json when available;
            # fall back to the index.
            live_url = _live_player_url()
            if (ENABLE_LIVE_PLAYER_REDIRECT
                    and _heartbeat_has_live_assignment(self.cache_dir)
                    and live_url
                    and _server_reachable(live_url, LIVE_PROBE_TIMEOUT_SECS)):
                connector = _connector_for_display_index(display_index)
                if connector:
                    client_id = _client_id_from_env() or _client_id_from_cache()
                    capability = _fetch_player_capability(live_url, client_id, display_index, self.cache_dir) if client_id else None
                    if capability:
                        renderer_url = f'http://127.0.0.1:{self.server.server_port}/'
                        if _server_supports_boot_post(live_url):
                            return self.send_text(200, _live_player_boot_post_html(live_url, connector, client_id, capability, renderer_url), 'text/html; charset=utf-8')
                        return self.send_text(200, _live_player_redirect_html(live_url, display_index, connector, client_id, capability, renderer_url), 'text/html; charset=utf-8')

            # No live server reachable (offline mode). Render the offline
            # cached layout from the renderer script's PLAYER_HTML constant.
            return self.send_text(200, self._cached_player_html(), 'text/html; charset=utf-8')
        if path == '/admin.html':
            return self.send_text(200, ADMIN_HTML, 'text/html; charset=utf-8')
        if path == '/api/admin/status':
            return self.send_text(200, json.dumps(_admin_status()), 'application/json')
        if path == '/api/admin/certificates':
            return self.send_text(200, json.dumps(_cert_info()), 'application/json')
        if path == '/api/admin/client-backup/download':
            query = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
            fname = (query.get('file') or [''])[0]
            safe_name = Path(fname).name
            root = _client_backup_root()
            candidate = root / safe_name
            metadata = os.lstat(candidate) if candidate.exists() or candidate.is_symlink() else None
            if metadata is None or stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
                return self.send_text(404, 'backup not found')
            target = candidate.resolve()
            try:
                target.relative_to(root.resolve())
            except Exception:
                return self.send_text(403, 'forbidden')
            try:
                data = _read_real_file(candidate, maximum=MAX_BACKUP_DOWNLOAD_BYTES)
            except ValueError as error:
                if 'exceeds' in str(error) or 'bounded' in str(error):
                    return self.send_text(413, 'backup too large')
                return self.send_text(403, 'forbidden')
            self.send_response(200)
            self.send_header('Content-Type', 'application/gzip')
            self.send_header('Content-Length', str(len(data)))
            self.send_header('Content-Disposition', 'attachment; filename="' + safe_name.replace('"', '') + '"')
            self.send_header('Cache-Control', 'no-store')
            self.end_headers(); self.wfile.write(data); return
        if path == '/api/admin/logs':
            query = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
            target = (query.get('target') or ['heartbeat'])[0]
            return self.send_text(200, json.dumps(_admin_logs(target)), 'application/json')
        if path == '/no-layout.html':
            display_index = int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0'))
            no_layout_path = Path(__file__).with_name('no-layout.html')
            html = _read_real_file(no_layout_path, MAX_STATIC_HTML_BYTES).decode('utf-8')
            html = html.replace('<title>Screentra Cast Player display</title>', f'<title>Screentra Cast Player display {display_index}</title>')
            return self.send_text(200, html, 'text/html; charset=utf-8')
        if path == '/touch-calibration.html':
            # Serve the touchscreen calibration test page. Lives next to
            # the renderer script and reads RIPLEY_DISPLAY_INDEX for the
            # results so per-display calibration is recorded separately.
            try:
                calibration_path = Path(__file__).with_name('touch-calibration.html')
                html = _read_real_file(calibration_path, MAX_STATIC_HTML_BYTES).decode('utf-8')
                return self.send_text(200, html, 'text/html; charset=utf-8')
            except FileNotFoundError:
                return self.send_text(404, 'calibration page not installed', 'text/plain')
        if path == '/api/emergency.json':
            display_index = int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0'))
            if _emergency is None:
                return self.send_text(200, json.dumps({'active': False, 'alert': None}), 'application/json')
            try:
                cfg_name = 'client-config.json' if display_index == 0 else f'display-config-{display_index}.json'
                cfg_path = Handler.cache_dir / cfg_name
                if cfg_path.exists():
                    cfg = _read_json_file(cfg_path, {})
                    if isinstance(cfg, dict) and 'emergency' in cfg:
                        _emergency.apply_config(Handler.cache_dir, cfg, display_index=display_index)
            except Exception:
                pass
            model = _emergency.overlay_model(Handler.cache_dir, display_index)
            return self.send_text(200, json.dumps(model), 'application/json')
        if path == '/api/live-available':
            # Offline-first (0.1.13): the cached page polls this and goes back to the live player once the
            # server answers again, so the display catches up on its own after an outage.
            live_url = _live_player_url()
            available = bool(ENABLE_LIVE_PLAYER_REDIRECT and live_url
                             and _heartbeat_has_live_assignment(self.cache_dir)
                             and _server_reachable(live_url, LIVE_PROBE_TIMEOUT_SECS))
            return self.send_text(200, json.dumps({'available': available}), 'application/json')
        if path == '/api/status.json':
            # Debug: track JS heartbeat from the kiosk page (UA has
            # 'Chrome' in it). External curls (this script's debugging)
            # don't reset the timer. If the page goes black but chromium
            # is still alive, JS may have stopped running (renderer
            # process stalled). A gap >15s since the last chrome hit is
            # a strong signal of that.
            import sys as _sys, time as _time
            _ua = self.headers.get('User-Agent', '')
            _is_chrome = 'Chrome' in _ua or 'Chromium' in _ua
            _now = _time.time()
            if _is_chrome:
                _last = getattr(Handler, '_last_chrome_status_hit', 0.0)
                _gap = _now - _last if _last else 0.0
                if _last and _gap > 15:
                    print(f'[{_time.strftime("%H:%M:%S")}] /api/status.json GAP={_gap:.1f}s from chrome  (JS may be stalled on page; check chromium renderer process)', file=_sys.stderr, flush=True)
                Handler._last_chrome_status_hit = _now
            else:
                # external probe — log but don't reset chrome timer
                print(f'[{_time.strftime("%H:%M:%S")}] /api/status.json external probe (UA={_ua[:40]!r})', file=_sys.stderr, flush=True)
            try:
                payload = _nl_status()
            except Exception as _e:
                import traceback as _tb; _tb.print_exc()
                payload = {'error': str(_e)}
            return self.send_text(200, json.dumps(payload), 'application/json')
        if path == '/api/touchscreen.json':
            try:
                devs = _nl_detect_touch_devices()
            except Exception as _e:
                import traceback as _tb; _tb.print_exc()
                devs = []
            sel = None
            _tp = Handler.cache_dir / 'touch-device.json'
            if _tp.exists():
                try:
                    sel = _read_json_file(_tp, {}).get('path')
                except Exception:
                    pass
            return self.send_text(200, json.dumps({'devices': devs, 'selected': sel}), 'application/json')
        if path == '/api/cursor-config.json':
            # Read hide_secs from RIPLEY_CURSOR_HIDE_SECS env (default 3.5).
            # The player installer sets this from the operator's kiosk-config,
            # which writes ~/.local/share/screentra-client/config.json.
            hide_secs = float(os.environ.get('RIPLEY_CURSOR_HIDE_SECS', '3.5'))
            return self.send_text(200, json.dumps({'hide_secs': hide_secs}), 'application/json')
        if path == '/api/touch-calibration.json':
            # GET: return last 5 calibration results (or 404 if none).
            calib_path = Handler.cache_dir / 'touch-calibration.json'
            if not calib_path.exists():
                return self.send_text(404, json.dumps({'error': 'no calibration yet'}), 'application/json')
            return self.send_text(200, json.dumps(_read_json_file(calib_path, [])), 'application/json')
        if path == '/health':
            return self.send_text(200, 'ok')
        if path == '/assigned-layout.json':
            display_index = int(os.environ.get('RIPLEY_DISPLAY_INDEX', '0'))
            target = self.cache_dir / f'assigned-layout-display-{display_index}.json'
            if display_index == 0 and not target.exists():
                target = self.cache_dir / 'assigned-layout.json'
            if not target.exists():
                return self.send_text(404, '{}', 'application/json')
            layout = _layout_with_capture_pin(_read_json_file(target, {}), self.cache_dir, display_index)
            return self.send_text(200, json.dumps(_camera_public_layout(layout)), 'application/json')
        if path == '/client-config.json':
            target = self.cache_dir / path.lstrip('/')
            if not target.exists():
                return self.send_text(404, '{}', 'application/json')
            return self.send_text(200, json.dumps(_read_json_file(target, {})), 'application/json')
        # Optional cached asset serving under cache/assets
        safe = Path(path.lstrip('/'))
        candidate = self.cache_dir / safe
        try:
            candidate_metadata = os.lstat(candidate)
        except FileNotFoundError:
            return self.send_text(404, 'not found')
        if stat.S_ISLNK(candidate_metadata.st_mode) or not stat.S_ISREG(candidate_metadata.st_mode):
            return self.send_text(403, 'forbidden')
        target = candidate.resolve()
        try:
            target.relative_to(self.cache_dir.resolve())
        except Exception:
            return self.send_text(403, 'forbidden')
        try:
            data = _read_real_file(candidate, maximum=MAX_CACHED_ASSET_BYTES)
        except ValueError as error:
            if 'exceeds' in str(error) or 'bounded' in str(error):
                return self.send_text(413, 'asset too large')
            return self.send_text(403, 'forbidden')
        self.send_response(200)
        self.send_header('Content-Type', mimetypes.guess_type(str(target))[0] or 'application/octet-stream')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers(); self.wfile.write(data); return
        return self.send_text(404, 'not found')

def main():
    ap=argparse.ArgumentParser()
    ap.add_argument('--host', default=os.environ.get('RIPLEY_RENDER_HOST','127.0.0.1'))
    ap.add_argument('--port', type=int, default=None)
    ap.add_argument('--cache-dir', default=os.environ.get('RIPLEY_CLIENT_CACHE_DIR', str(Path.home()/'.local/share/screentra-client/cache')))
    args=ap.parse_args()
    if args.port is None:
        args.port = int(os.environ.get('RIPLEY_RENDER_PORT', str(int(os.environ.get('RIPLEY_RENDER_BASE_PORT','3900')) + int(os.environ.get('RIPLEY_DISPLAY_INDEX','0')))))
    Handler.cache_dir=Path(args.cache_dir)
    _ensure_real_directory(Handler.cache_dir, create=True)
    print(f'Screentra Cast cached player renderer listening on http://{args.host}:{args.port}/ using {Handler.cache_dir}', flush=True)
    threading.Thread(target=_live_data_warm_loop, args=(Handler.cache_dir,), daemon=True, name='live-data-warm').start()
    threading.Thread(target=_offline_flush_loop, args=(Handler.cache_dir,), daemon=True, name='offline-spool-flush').start()
    threading.Thread(target=_player_runtime_loop, args=(Handler.cache_dir,), daemon=True, name='player-runtime').start()
    ThreadingHTTPServer((args.host,args.port), Handler).serve_forever()
if __name__=='__main__': main()
