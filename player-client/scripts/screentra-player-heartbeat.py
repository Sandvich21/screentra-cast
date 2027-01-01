#!/usr/bin/env python3
"""Screentra Cast client/client heartbeat agent.

Posts system metrics to the Screentra Cast signage server so the Connected Clients panel
can show enrolled player uptime and usage.
"""
import argparse
from datetime import datetime, timezone
import ctypes
import hashlib
import io
import json
import math
import os
import posixpath
import random
import re
import shutil
import selectors
import ssl
import socket
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.request
from urllib.parse import quote, urlparse
import importlib.util
import sys as _sys
_display_detect_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'screentra-display-detect.py')
_spec = importlib.util.spec_from_file_location('screentra_display_detect', _display_detect_path)
_mod = importlib.util.module_from_spec(_spec)
_sys.modules['screentra_display_detect'] = _mod
_spec.loader.exec_module(_mod)
detect_displays = _mod.detect_displays
_status_report_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'screentra-client-status-report-admission.py')
_status_report_spec = importlib.util.spec_from_file_location('screentra_client_status_report_admission', _status_report_path)
_status_report_mod = importlib.util.module_from_spec(_status_report_spec)
_sys.modules['screentra_client_status_report_admission'] = _status_report_mod
_status_report_spec.loader.exec_module(_status_report_mod)
validate_status_report = _status_report_mod.validate_status_report
_watchdog_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'screentra-player-watchdog.py')
_watchdog = None
if os.path.isfile(_watchdog_path):
    _watchdog_spec = importlib.util.spec_from_file_location('screentra_player_watchdog', _watchdog_path)
    _watchdog = importlib.util.module_from_spec(_watchdog_spec)
    _sys.modules['screentra_player_watchdog'] = _watchdog
    _watchdog_spec.loader.exec_module(_watchdog)
_emergency_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'screentra-player-emergency.py')
_emergency = None
if os.path.isfile(_emergency_path):
    _emergency_spec = importlib.util.spec_from_file_location('screentra_player_emergency', _emergency_path)
    _emergency = importlib.util.module_from_spec(_emergency_spec)
    _sys.modules['screentra_player_emergency'] = _emergency
    _emergency_spec.loader.exec_module(_emergency)
_prefetch_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'screentra-player-prefetch.py')
_prefetch = None
if os.path.isfile(_prefetch_path):
    _prefetch_spec = importlib.util.spec_from_file_location('screentra_player_prefetch', _prefetch_path)
    _prefetch = importlib.util.module_from_spec(_prefetch_spec)
    _sys.modules['screentra_player_prefetch'] = _prefetch
    _prefetch_spec.loader.exec_module(_prefetch)

from pathlib import Path

MAX_JSON_FILE_BYTES = 1 << 20
MAX_COMMAND_RESPONSE_BYTES = 64 * 1024
MAX_TEXT_RESPONSE_BYTES = 64 * 1024
MAX_PROC_METRICS_BYTES = 64 * 1024
# Keep the last-known-good layout indefinitely when the server reports no
# assignment.  This is intentionally temporary: a transient server/config
# race must never replace working signage with a no-layout screen.  A later
# assignment still replaces the cached layout normally; restore an explicit
# unassignment policy here when operators want that behavior again.
PRESERVE_CACHED_LAYOUT_ON_UNASSIGNED = True
# Fleet remote actions delivered to the actor, including diagnostics.
SUPPORTED_REMOTE_ACTIONS = (
    'restart_renderer', 'restart_kiosk', 'restart_kiosk_display',
    'reload_layout', 'refresh_cache', 'pull_logs', 'clear_cache', 'update_client',
    'set_display_count', 'set_touch_binding', 'bluetooth_scan',
    'bluetooth_connect', 'audio_list', 'audio_set_default',
    'audio_set_volume', 'restart_client', 'start_display_preview',
    'stop_display_preview', 'ddc_set', 'display_settings', 'display_power', 'cec_send',
    'ir_send', 'client_service_status', 'client_service_rollback_request',
    'client_service_transcribe_request',
)
_diagnostics_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'screentra-player-diagnostics.py')
_diagnostics = None
if os.path.isfile(_diagnostics_path):
    _diagnostics_spec = importlib.util.spec_from_file_location('screentra_player_diagnostics', _diagnostics_path)
    _diagnostics = importlib.util.module_from_spec(_diagnostics_spec)
    _sys.modules['screentra_player_diagnostics'] = _diagnostics
    _diagnostics_spec.loader.exec_module(_diagnostics)
# Retained for compatibility with diagnostics/tests that report the old
# confirmation interval; the temporary preserve policy above takes precedence.
LAYOUT_UNASSIGNED_GRACE_SECONDS = 120


def _read_bounded_local_text(path: str, maximum: int = MAX_PROC_METRICS_BYTES) -> str:
    with open(path, 'rb') as handle:
        return handle.read(maximum).decode('utf-8', errors='replace')


def _read_bounded_response(response, maximum):
    if isinstance(maximum, bool) or not isinstance(maximum, int) or maximum < 1:
        raise ValueError('response bound is invalid')
    data = response.read(maximum + 1)
    if not isinstance(data, (bytes, bytearray)) or len(data) > maximum:
        raise ValueError('server response exceeds its bound')
    return bytes(data).decode('utf-8')


def client_pairing_code(client_id):
    """Return the short physical-confirmation code for a client ID."""
    digest = hashlib.sha256(b'screentra-cast-pairing-v1\0' + str(client_id).encode('utf-8')).digest()
    return f'{int.from_bytes(digest[:4], "big") % 1_000_000:06d}'


def _read_json_file(path: Path, default):
    try:
        raw = _read_real_file(path)
        if len(raw) > MAX_JSON_FILE_BYTES:
            return default
        return _parse_server_json(raw.decode('utf-8'))
    except Exception:
        return default


def _atomic_write_text(path: Path, text: str, mode: int = 0o600) -> None:
    """Replace a cache JSON file atomically and keep it owner-readable."""
    _ensure_real_directory(path.parent, create=True)
    os.chmod(path.parent, 0o700)
    fd, temporary_name = tempfile.mkstemp(
        prefix=f'.{path.name}.', suffix='.tmp', dir=str(path.parent)
    )
    temporary = Path(temporary_name)
    try:
        with os.fdopen(fd, 'w', encoding='utf-8') as handle:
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


def _atomic_write_text_if_changed(path: Path, text: str, mode: int = 0o600) -> bool:
    """Atomically replace a cache file only when its contents changed."""
    try:
        current = _read_real_file(
            path,
            max_bytes=max(MAX_JSON_FILE_BYTES, len(text.encode('utf-8'))),
        )
        if current == text.encode('utf-8'):
            return False
    except (FileNotFoundError, OSError, ValueError):
        pass
    _atomic_write_text(path, text, mode=mode)
    return True


def _write_status_report(path: Path, status):
    """Persist only a report admitted by the metadata-only status boundary."""
    validate_status_report(status)
    comparable = dict(status)
    comparable.pop('at', None)
    try:
        previous = _read_cache_json(path, {})
        if isinstance(previous, dict):
            previous_comparable = dict(previous)
            previous_comparable.pop('at', None)
            if previous_comparable == comparable:
                return False
    except (OSError, UnicodeError, ValueError, json.JSONDecodeError):
        pass
    _atomic_write_text(path, json.dumps(status, indent=2))
    return True


def _display_governance_count(which):
    """Read config.json and return the display-count governance value.

    `which` is 'installer' (always-defined, what the installer detected) or
    'override' (operator-set, may be None). Missing/corrupt config.json is
    treated as "0" / None — the heartbeat will publish zero and the server
    will leave the existing row's value alone (operator_set is preserved by
    the server-side UPSERT).
    """
    try:
        cfg_path = Path(os.environ.get('RIPLEY_CLIENT_DIR',
                   str(Path.home() / '.local/share/screentra-client'))) / 'config.json'
        if not cfg_path.exists():
            return None if which == 'override' else 0
        cfg = _read_json_file(cfg_path, {})
    except Exception:
        return None if which == 'override' else 0
    if which == 'installer':
        v = cfg.get('installer_detected_max_displays')
        return int(v) if v is not None else 0
    # override
    v = cfg.get('max_displays')
    return int(v) if v is not None else None


def _read_theme():
    """Read theme from localStorage-style client config JSON (set by admin UI)."""
    try:
        cfg_path = Path(os.environ.get('RIPLEY_CLIENT_CACHE_DIR',
                   str(Path.home() / '.local/share/screentra-client/cache'))) / 'client-config.json'
        if not cfg_path.exists():
            return None
        cfg = _read_json_file(cfg_path, {})
        theme = cfg.get('theme')
        return theme if theme in ('midnight', 'light', 'classic') else None
    except Exception:
        return None


def _touch_binding():
    try:
        cfg_path = Path(os.environ.get('RIPLEY_CLIENT_DIR',
                   str(Path.home() / '.local/share/screentra-client'))) / 'config.json'
        if not cfg_path.exists():
            return None
        cfg = _read_json_file(cfg_path, {})
        binding = cfg.get('touch_binding')
        return binding if isinstance(binding, dict) else None
    except Exception:
        return None


MAX_LOCAL_PROBE_OUTPUT_BYTES = 4096


def _bound_local_probe_output(value: str) -> str:
    encoded = str(value).encode('utf-8', errors='replace')
    return encoded[:MAX_LOCAL_PROBE_OUTPUT_BYTES].decode('utf-8', errors='ignore')


def _run_bounded_probe(args, maximum=MAX_LOCAL_PROBE_OUTPUT_BYTES, timeout=3):
    process = None
    try:
        process = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        selector = selectors.DefaultSelector()
        output = bytearray()
        selector.register(process.stdout, selectors.EVENT_READ)
        deadline = time.monotonic() + timeout
        try:
            while selector.get_map():
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError('probe timed out')
                for key, _ in selector.select(remaining):
                    chunk = os.read(key.fileobj.fileno(), 8192)
                    if not chunk:
                        selector.unregister(key.fileobj)
                        key.fileobj.close()
                        continue
                    if len(output) + len(chunk) > maximum:
                        raise ValueError('probe output exceeded its limit')
                    output.extend(chunk)
        finally:
            selector.close()
        return process.wait(timeout=max(0.1, deadline - time.monotonic())), bytes(output)
    except Exception:
        if process is not None and process.poll() is None:
            process.kill()
            process.wait(timeout=1)
        return None, b''
    finally:
        if process is not None and process.stdout is not None:
            process.stdout.close()


def run(cmd):
    commands = {
        "hostname -I | awk '{print $1}'": ['hostname', '-I'],
        'cat /etc/machine-id': ['cat', '/etc/machine-id'],
    }
    args = commands.get(cmd)
    if args is None:
        return ''
    try:
        returncode, raw = _run_bounded_probe(args)
        if returncode != 0:
            return ''
        output = _bound_local_probe_output(raw.decode('utf-8', errors='replace'))
        return output.strip().split()[0] if output.strip() else ''
    except Exception:
        return ''


def read_mem():
    values = {}
    try:
        for line in _read_bounded_local_text('/proc/meminfo').splitlines():
            k, v = line.split(':', 1)
            values[k] = int(v.strip().split()[0]) * 1024
    except Exception:
        pass
    total = values.get('MemTotal')
    available = values.get('MemAvailable')
    used = total - available if total and available else None
    return used, total


def read_disk(path='/'):
    try:
        st = os.statvfs(path)
        total = st.f_blocks * st.f_frsize
        avail = st.f_bavail * st.f_frsize
        return total - avail, total
    except Exception:
        return None, None


def read_uptime():
    try:
        return int(float(_read_bounded_local_text('/proc/uptime', 256).split()[0]))
    except Exception:
        return None


def read_cpu_usage(interval=0.25):
    def sample():
        fields = [int(x) for x in _read_bounded_local_text('/proc/stat').splitlines()[0].split()[1:]]
        idle = fields[3] + fields[4]
        total = sum(fields)
        return idle, total
    try:
        idle1, total1 = sample()
        time.sleep(interval)
        idle2, total2 = sample()
        total_delta = total2 - total1
        idle_delta = idle2 - idle1
        if total_delta <= 0:
            return None
        return round((1 - idle_delta / total_delta) * 100, 2)
    except Exception:
        return None


def read_cpu_temp():
    candidates = []
    try:
        for path in Path('/sys/class/thermal').glob('thermal_zone*/temp'):
            type_path = path.parent / 'type'
            typ = _read_bounded_local_text(str(type_path), 256).strip().lower() if type_path.exists() else ''
            score = 0 if any(key in typ for key in ('cpu', 'x86_pkg_temp', 'k10temp', 'tctl', 'soc')) else 1
            candidates.append((score, path))
    except Exception:
        pass
    try:
        for path in Path('/sys/class/hwmon').glob('hwmon*/temp*_input'):
            label_path = path.with_name(path.name.replace('_input', '_label'))
            label = _read_bounded_local_text(str(label_path), 256).strip().lower() if label_path.exists() else ''
            score = 0 if any(key in label for key in ('cpu', 'tctl', 'tdie', 'package', 'soc')) else 2
            candidates.append((score, path))
    except Exception:
        pass
    for _, path in sorted(candidates, key=lambda item: item[0]):
        try:
            raw = int(_read_bounded_local_text(str(path), 128).strip())
            celsius = raw / 1000.0 if raw > 1000 else float(raw)
            if -20.0 < celsius < 130.0:
                return round(celsius, 1)
        except Exception:
            continue
    return None


def local_ip():
    ip = run("hostname -I | awk '{print $1}'")
    if ip:
        return ip
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.connect(('8.8.8.8', 80))
        ip = s.getsockname()[0]
        s.close()
        return ip
    except Exception:
        return '127.0.0.1'


def payload(args):
    mem_used, mem_total = read_mem()
    disk_used, disk_total = read_disk('/')
    hostname = socket.gethostname()
    client_id = args.client_id or run('cat /etc/machine-id') or hostname
    result, result_path = read_command_result(args.cache_dir)
    last_command_result = None
    last_command_at = None
    if result:
        last_command_result = preserve_command_id(result)
        last_command_at = result.get('finished_at') or result.get('started_at')
    displays = detect_displays(max_displays=getattr(args, 'max_displays', 4))
    active_layout_id = args.active_layout_id
    active_layout_revision = None
    try:
        cached_cfg = Path(args.cache_dir, 'client-config.json')
        if cached_cfg.exists():
            cached = _read_json_file(cached_cfg, {})
            active_layout_id = active_layout_id or cached.get('assigned_layout_id')
            value = cached.get('active_layout_revision')
            active_layout_revision = int(value) if value is not None else None
    except Exception:
        pass
    for display in displays:
        try:
            display_index = int(display.get('display_index', 0))
            display_cfg_path = Path(args.cache_dir, 'client-config.json' if display_index == 0 else f'display-config-{display_index}.json')
            display_cfg = _read_json_file(display_cfg_path, {})
            display['active_layout_id'] = display_cfg.get('assigned_layout_id') or active_layout_id
            value = display_cfg.get('active_layout_revision')
            display['active_layout_revision'] = int(value) if value is not None else active_layout_revision
        except Exception:
            display['active_layout_id'] = active_layout_id
            display['active_layout_revision'] = active_layout_revision
    data = {
        'client_agent': True,
        'client_installed': True,
        'identity_source': 'persistent_client_id',
        'client_id': client_id,
        'pairing_code': client_pairing_code(client_id),
        'hostname': args.name or hostname,
        'address': local_ip(),
        'role': args.role,
        'version': args.version,
        'uptime_seconds': read_uptime(),
        'cpu_usage': read_cpu_usage(),
        'cpu_temp': read_cpu_temp(),
        'memory_used': mem_used,
        'memory_total': mem_total,
        'disk_used': disk_used,
        'disk_total': disk_total,
        'active_layout_id': active_layout_id,
        'active_layout_revision': active_layout_revision,
        'last_command_result': last_command_result,
        'last_command_at': last_command_at,
        'displays': displays,
        # Display count governance (Phase 1A, 2026-08-02). Read from
        # config.json which the installer writes after DRM detection, and the
        # admin /admin/display page can update. Heartbeat is the carrier;
        # the server stores both fields verbatim.
        'installer_detected_max_displays': _display_governance_count('installer'),
        'max_displays': _display_governance_count('override'),
        'touch_binding': _touch_binding(),
        'theme': _read_theme(),
        'emergency': True,
        'cups_ready': _cups_ready(),
    }
    watchdog_report = _watchdog_payload(args.cache_dir)
    if watchdog_report is not None:
        data['watchdog'] = watchdog_report
    update_result = _last_update_result()
    if update_result is not None:
        data['last_update_result'] = update_result
    prefetch_status = _prefetch_status(args.cache_dir)
    if prefetch_status is not None:
        data['prefetch'] = prefetch_status
    return data


def _cups_ready():
    """True when localhost cupsd accepts connections. Older servers ignore the field."""
    try:
        sock = socket.create_connection(('127.0.0.1', 631), 0.4)
        sock.close()
        return True
    except Exception:
        return False


def _prefetch_status(cache_dir):
    if _prefetch is None:
        return None
    try:
        return _prefetch.read_status(cache_dir)
    except Exception:
        return None


def _update_result_path():
    override = os.environ.get('SCREENTRA_UPDATE_RESULT_FILE', '').strip()
    if override:
        return Path(override)
    root = os.environ.get('SCREENTRA_UPDATE_ROOT', '').rstrip('/')
    if root:
        return Path(root + '/var/lib/screentra-cast/update/result.json')
    return Path('/var/lib/screentra-cast/update/result.json')


def _last_update_result():
    path = _update_result_path()
    if not path.is_file():
        return None
    try:
        data = _read_json_file(path, None)
    except Exception:
        return None
    if not isinstance(data, dict):
        return None
    allowed = (
        'ok', 'updated', 'verified', 'rolled_back', 'pending', 'from_version',
        'attempted_version', 'reason', 'error', 'sha256', 'command_id',
        'started_at', 'finished_at', 'verified_at', 'rolled_back_at',
        'checked_at', 'updated_at', 'loop_guard', 'restored_healthy',
    )
    bounded = {}
    for key in allowed:
        if key not in data:
            continue
        value = data[key]
        if isinstance(value, str):
            bounded[key] = value[:400]
        elif isinstance(value, (bool, int, float)):
            bounded[key] = value
    return bounded or None


def mark_update_heartbeat_ok(cache_dir, version):
    """Record a successful register so the root updater can finish verification."""
    try:
        marker = Path(cache_dir) / 'update-heartbeat-ok.json'
        _ensure_real_directory(marker.parent, create=True)
        payload = {
            'version': str(version or '')[:64],
            'registered_at': time.time(),
        }
        _atomic_write_text(marker, json.dumps(payload, separators=(',', ':')))
    except Exception as exc:
        print(f'update heartbeat marker skipped: {exc}', flush=True)


def _watchdog_payload(cache_dir):
    if _watchdog is None:
        return None
    try:
        return _watchdog.load_watchdog_report(cache_dir)
    except Exception:
        return None


def _watchdog_state_is_fresh(cache_dir):
    if _watchdog is None:
        return False
    try:
        return _watchdog.load_watchdog_report(cache_dir) is not None
    except Exception:
        return False


def maybe_run_watchdog_fallback(args):
    """Sample displays when the watching actor has not written fresh state."""
    if _watchdog is None or _watchdog_state_is_fresh(args.cache_dir):
        return
    cache_dir = Path(args.cache_dir)
    actor = None
    actor_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'screentra-player-actor.py')
    installed_actor = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'screentra-client-actor.py')
    for candidate in (actor_path, installed_actor):
        if os.path.isfile(candidate):
            spec = importlib.util.spec_from_file_location('screentra_player_actor_watchdog', candidate)
            actor = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(actor)
            break

    def recover(display_index):
        if actor is None:
            return False, 'actor is unavailable for tier 1 recovery'
        result = actor.execute(
            'restart_renderer',
            {'display_index': display_index},
            {'server': args.server, 'client_id': args.client_id or '', 'cache_dir': str(cache_dir)},
        )
        return bool(result.get('ok')), str(result.get('message') or '')

    def preview_alive(display_index):
        if actor is None:
            return False
        return actor._preview_process_alive(actor._preview_pid_path(cache_dir, display_index))

    def power_state(connector):
        if actor is None:
            return None
        return actor.current_display_power_state(connector, actor._preview_wayland_env())

    try:
        _watchdog.run_watchdog_tick(
            cache_dir,
            adopted=bool(args.server),
            recover_fn=recover,
            power_state_fn=power_state,
            preview_alive_fn=preview_alive,
        )
    except Exception as exc:
        print(f'watchdog fallback skipped: {exc}', flush=True)




def tls_context():
    """Use the Screentra Cast CA bundle directly when present, independent of OS trust."""
    cafile = os.environ.get('RIPLEY_CA_CERT') or str(Path.home() / '.local/share/screentra-client/screentra-cast-signage-ca.crt')
    if not cafile or not Path(cafile).is_file():
        raise RuntimeError('Screentra Cast CA certificate is unavailable')
    try:
        return ssl.create_default_context(
            cadata=_read_real_file(Path(cafile), max_bytes=256 * 1024).decode('utf-8')
        )
    except Exception as e:
        raise RuntimeError('Screentra Cast CA certificate is invalid') from e


def validate_server_url(server):
    parsed = urlparse((server or '').strip())
    if parsed.scheme not in ('https', 'http') or not parsed.hostname:
        raise ValueError('server URL must include an https:// origin')
    if parsed.scheme == 'http' and parsed.hostname not in ('127.0.0.1', 'localhost', '::1'):
        raise ValueError('non-loopback server URLs must use HTTPS')
    return parsed


CLIENT_INSTALL_DIRNAME = '.local/share/screentra-client'
SERVERS_JSON_NAME = 'servers.json'
CURRENT_SERVER_NAME = 'server'
DEFAULT_FAILOVER_THRESHOLD = 3
MAX_FAILOVER_THRESHOLD = 100
MAX_SERVERS_LIST = 16


def client_install_dir():
    return Path.home() / CLIENT_INSTALL_DIRNAME


def current_server_path(install_dir=None):
    return Path(install_dir or client_install_dir()) / CURRENT_SERVER_NAME


def servers_json_path(install_dir=None):
    return Path(install_dir or client_install_dir()) / SERVERS_JSON_NAME


def normalize_server_origin(server):
    """Return a canonical origin after the existing URL/TLS policy check."""
    parsed = validate_server_url(server)
    host = parsed.hostname
    if ':' in host and not host.startswith('['):
        host = f'[{host}]'
    origin = f'{parsed.scheme}://{host}'
    if parsed.port:
        origin = f'{origin}:{parsed.port}'
    return origin


def failover_threshold():
    raw = os.environ.get('SCREENTRA_FAILOVER_THRESHOLD', str(DEFAULT_FAILOVER_THRESHOLD))
    try:
        value = int(str(raw).strip())
    except (TypeError, ValueError):
        return DEFAULT_FAILOVER_THRESHOLD
    if value < 1:
        return DEFAULT_FAILOVER_THRESHOLD
    return min(value, MAX_FAILOVER_THRESHOLD)


def read_current_server(install_dir=None, fallback=None):
    path = current_server_path(install_dir)
    try:
        value = _read_real_file(path, max_bytes=4096).decode('utf-8').strip()
        if value:
            return normalize_server_origin(value)
    except Exception:
        pass
    if fallback:
        try:
            return normalize_server_origin(fallback)
        except Exception:
            return str(fallback).strip().rstrip('/')
    return None


UNADOPTED_WAIT_POLL_SECONDS = 1.0


def configured_server_url(cli_server=None, install_dir=None):
    """Return a usable server URL from CLI, files, or environment, else None."""
    candidates = []
    if isinstance(cli_server, str) and cli_server.strip():
        candidates.append(cli_server.strip())
    shared = read_current_server(install_dir=install_dir, fallback=None)
    if shared:
        candidates.append(shared)
    for env_name in ('RIPLEY_SERVER_URL', 'SCREENTRA_SERVER_URL'):
        value = (os.environ.get(env_name) or '').strip()
        if value:
            candidates.append(value)
    candidates.extend(read_servers_list(install_dir))
    seen = set()
    for candidate in candidates:
        if candidate in seen:
            continue
        seen.add(candidate)
        try:
            return normalize_server_origin(candidate)
        except Exception:
            continue
    return None


def wait_for_configured_server(cli_server=None, install_dir=None, poll_seconds=None, sleeper=None):
    """Block until a server URL appears, then return it.

    Unadopted clients start with no server file. Adoption (or a later manual
    write) creates the file; this loop notices it without a service restart.
    """
    poll = UNADOPTED_WAIT_POLL_SECONDS if poll_seconds is None else max(0.05, float(poll_seconds))
    sleep = time.sleep if sleeper is None else sleeper
    announced = False
    while True:
        server = configured_server_url(cli_server=cli_server, install_dir=install_dir)
        if server:
            if announced:
                print(f'server URL is now configured: {server}', flush=True)
            return server
        if not announced:
            print('waiting for adoption: no server URL configured yet', flush=True)
            announced = True
        sleep(poll)


def write_current_server(server, install_dir=None):
    origin = normalize_server_origin(server)
    path = current_server_path(install_dir)
    _ensure_real_directory(path.parent, create=True)
    _atomic_write_text_if_changed(path, origin + '\n', mode=0o600)
    return origin


def validated_servers_list(raw):
    """Validate every advertised server URL. Reject the whole list on any bad entry."""
    if not isinstance(raw, list) or not raw or len(raw) > MAX_SERVERS_LIST:
        return None
    servers = []
    seen = set()
    for item in raw:
        if not isinstance(item, str):
            return None
        try:
            origin = normalize_server_origin(item)
        except Exception:
            return None
        if origin not in seen:
            seen.add(origin)
            servers.append(origin)
    return servers or None


def read_servers_list(install_dir=None):
    path = servers_json_path(install_dir)
    try:
        payload = _parse_server_json(_read_real_file(path, max_bytes=MAX_JSON_FILE_BYTES).decode('utf-8'))
    except Exception:
        return []
    if isinstance(payload, dict):
        raw = payload.get('servers')
    else:
        raw = payload
    return validated_servers_list(raw) or []


def persist_servers_list(servers, install_dir=None):
    validated = validated_servers_list(servers)
    if not validated:
        return []
    path = servers_json_path(install_dir)
    _ensure_real_directory(path.parent, create=True)
    _atomic_write_text(path, json.dumps({'servers': validated}, indent=2) + '\n', mode=0o600)
    return validated


def apply_register_servers(response, current_server, install_dir=None):
    """Persist a register response servers list and keep the working server valid."""
    if not isinstance(response, dict) or 'servers' not in response:
        return current_server, read_servers_list(install_dir)
    servers = validated_servers_list(response.get('servers'))
    if not servers:
        return current_server, read_servers_list(install_dir)
    persist_servers_list(servers, install_dir)
    try:
        current = normalize_server_origin(current_server) if current_server else None
    except Exception:
        current = None
    if current not in servers:
        current = servers[0]
    write_current_server(current, install_dir)
    return current, servers


def next_failover_server(servers, current_server):
    if not isinstance(servers, list) or len(servers) < 2:
        return None
    try:
        current = normalize_server_origin(current_server) if current_server else None
    except Exception:
        current = None
    try:
        index = servers.index(current)
    except ValueError:
        return servers[0]
    return servers[(index + 1) % len(servers)]


def record_failed_server(failed_servers, server):
    pending = list(failed_servers or [])
    try:
        origin = normalize_server_origin(server)
    except Exception:
        origin = str(server or '').strip().rstrip('/')
    if origin and origin not in pending:
        pending.append(origin)
    return pending[:MAX_SERVERS_LIST]


class CheckinFailoverState:
    """In-memory failover bookkeeping for one heartbeat process."""

    def __init__(self, current_server, install_dir=None):
        self.install_dir = Path(install_dir) if install_dir is not None else client_install_dir()
        self.current_server = read_current_server(self.install_dir, fallback=current_server) or current_server
        self.servers = read_servers_list(self.install_dir)
        self.consecutive_failures = 0
        self.pending_failed_servers = []
        self.reported_failed_servers = []

    def refresh_current_server(self, fallback=None):
        resolved = read_current_server(self.install_dir, fallback=fallback or self.current_server)
        if resolved:
            self.current_server = resolved
        stored = read_servers_list(self.install_dir)
        if stored:
            self.servers = stored
        return self.current_server

    def attach_failed_servers(self, data):
        payload = dict(data)
        if self.pending_failed_servers:
            payload['failed_servers'] = list(self.pending_failed_servers)
            self.reported_failed_servers = list(self.pending_failed_servers)
        else:
            self.reported_failed_servers = []
        return payload

    def on_success(self, response):
        self.consecutive_failures = 0
        if self.reported_failed_servers:
            self.pending_failed_servers = [
                item for item in self.pending_failed_servers
                if item not in self.reported_failed_servers
            ]
            self.reported_failed_servers = []
        if isinstance(response, dict) and 'servers' in response:
            current, servers = apply_register_servers(
                response, self.current_server, self.install_dir
            )
            if current:
                self.current_server = current
            if servers:
                self.servers = servers
        return self.current_server

    def on_failure(self):
        self.consecutive_failures += 1
        if self.consecutive_failures < failover_threshold():
            return self.current_server
        nxt = next_failover_server(self.servers, self.current_server)
        if not nxt or nxt == self.current_server:
            return self.current_server
        self.pending_failed_servers = record_failed_server(
            self.pending_failed_servers, self.current_server
        )
        self.current_server = write_current_server(nxt, self.install_dir)
        self.consecutive_failures = 0
        print(
            f'heartbeat failover: switching to {self.current_server} after '
            f'{failover_threshold()} consecutive check-in failures',
            flush=True,
        )
        return self.current_server

def urlopen_ripley(req, timeout=10):
    kw = {'timeout': timeout}
    parsed = validate_server_url(req.full_url)
    if parsed.scheme == 'https':
        ctx = tls_context()
        kw['context'] = ctx
    return urllib.request.urlopen(req, **kw)


def client_auth_token():
    """Read the per-client token without ever printing or logging it."""
    token = os.environ.get('RIPLEY_CLIENT_AUTH_TOKEN', '').strip()
    if token:
        return token
    path = os.environ.get(
        'RIPLEY_CLIENT_AUTH_TOKEN_FILE',
        str(Path.home() / '.local/share/screentra-client/client-auth-token'),
    )
    try:
        return _read_real_file(Path(path), max_bytes=4096).decode('utf-8').strip()
    except (OSError, UnicodeError, ValueError):
        return ''


def client_auth_headers(token=None):
    token = client_auth_token() if token is None else str(token).strip()
    return {'X-SCREENTRA-CLIENT-TOKEN': token} if token else {}


ADDON_API_VERSION = '1'
MAX_ADDON_PACKAGE_BYTES = 8 * 1024 * 1024
MAX_ADDON_EXTRACTED_BYTES = 8 * 1024 * 1024
MAX_ADDON_MEMBER_BYTES = 4 * 1024 * 1024
MAX_ADDON_MANIFEST_BYTES = 256 * 1024
MAX_ADDON_SIGNATURE_BYTES = 16 * 1024
ADDON_ID_RE = re.compile(r'^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$')
ADDON_VERSION_RE = re.compile(r'^[a-z0-9][a-z0-9._-]{0,63}$')
CLIENT_CAPABILITIES = frozenset({
    'render_only',
    'camera_capture',
    'microphone_capture',
    'local_inference',
    'client_service',
})
CLIENT_SERVICE_FIELDS = frozenset({
    'id',
    'image',
    'image_digest',
    'socket_name',
    'cpu_millis',
    'memory_bytes',
    'pids',
    'writable_bytes',
    'model_id',
    'model_sha256',
})
GENERIC_ADDON_ERROR = 'signed addon cache update failed'
GENERIC_INVENTORY_ERROR = 'addon inventory unavailable'


def _absolute_path(path):
    return Path(os.path.abspath(os.fspath(path)))


def _ensure_real_directory(path, create=False):
    """Validate or create a directory without following symlinked ancestors."""
    current = Path(_absolute_path(path).anchor)
    parts = _absolute_path(path).parts[1:]
    for part in parts:
        current /= part
        try:
            metadata = os.lstat(current)
        except FileNotFoundError:
            if not create:
                return False
            current.mkdir()
            metadata = os.lstat(current)
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
            raise ValueError('addon cache directory is not a real directory')
    return True


def _path_exists(path):
    try:
        os.lstat(path)
        return True
    except FileNotFoundError:
        return False


def _reject_symlinked_ancestors(path):
    current = Path(_absolute_path(path).anchor)
    for part in _absolute_path(path).parts[1:]:
        current /= part
        try:
            metadata = os.lstat(current)
        except FileNotFoundError:
            break
        if stat.S_ISLNK(metadata.st_mode):
            raise ValueError('addon cache path contains a symlink')


def _require_real_file(path):
    """Reject symlinks and non-regular files before cache reads."""
    _reject_symlinked_ancestors(path)
    metadata = os.lstat(path)
    if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
        raise ValueError('addon cache file is not a regular file')
    return metadata


def _read_real_file(path, max_bytes=MAX_JSON_FILE_BYTES):
    _require_real_file(path)
    flags = os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0)
    descriptor = os.open(os.fspath(path), flags)
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > max_bytes:
            raise ValueError('addon cache file exceeds its bound')
        return os.read(descriptor, max_bytes + 1)
    finally:
        os.close(descriptor)


def _read_cache_json(path, default):
    if not _path_exists(path):
        return default
    try:
        return _parse_server_json(_read_real_file(path).decode('utf-8'))
    except (OSError, UnicodeError, ValueError, json.JSONDecodeError):
        raise ValueError('addon cache metadata is invalid')


def _validate_addon_version(version):
    if not isinstance(version, str) or not ADDON_VERSION_RE.fullmatch(version):
        raise ValueError('addon inventory contains an unsafe version')
    return version


def _validate_client_service_token(value, field):
    if not isinstance(value, str) or not 0 < len(value) <= 64 or not re.fullmatch(r'[a-z0-9._-]+', value):
        raise ValueError(f'invalid client service {field}')


def _validate_client_service_image(value):
    if (
        not isinstance(value, str)
        or not value
        or len(value) > 255
        or '..' in value
        or '://' in value
        or ':' in value
        or '@' in value
        or '//' in value
        or value.startswith('/')
        or value.endswith('/')
        or any(not (character.isascii() and (character.isalnum() or character in '._-/')) for character in value)
        or any(
            not component
            or component in ('.', '..')
            or not component[0].isascii()
            or not component[0].isalnum()
            or not component[-1].isascii()
            or not component[-1].isalnum()
            for component in value.split('/')
        )
    ):
        raise ValueError('invalid client service image reference')


def _validate_client_service_model_identity(service):
    model_id = service.get('model_id')
    model_sha256 = service.get('model_sha256')
    if (model_id is None) != (model_sha256 is None):
        raise ValueError('client service model_id and model_sha256 must be declared together')
    if model_id is not None:
        _validate_client_service_token(model_id, 'model id')
        if not isinstance(model_sha256, str) or not re.fullmatch(r'[0-9a-f]{64}', model_sha256):
            raise ValueError('client service model_sha256 must be a lowercase hexadecimal digest')


def _validate_client_extension_capabilities(manifest):
    capabilities = manifest.get('client_capabilities', [])
    if not isinstance(capabilities, list):
        raise ValueError('client_capabilities must be a list')
    seen = set()
    for capability in capabilities:
        if not isinstance(capability, str) or capability not in CLIENT_CAPABILITIES:
            raise ValueError('unsupported client capability')
        if capability in seen:
            raise ValueError('duplicate client capability')
        seen.add(capability)
    if 'local_inference' in seen and 'microphone_capture' not in seen:
        raise ValueError('local_inference requires microphone_capture')
    if 'local_inference' in seen and 'client_service' not in seen:
        raise ValueError('local_inference requires client_service')
    requests_service = 'client_service' in seen
    service = manifest.get('client_service')
    if requests_service != (service is not None):
        raise ValueError('client_service capability and metadata must be declared together')
    if service is None:
        return
    if not isinstance(service, dict) or set(service) - CLIENT_SERVICE_FIELDS:
        raise ValueError('client service metadata contains unsupported fields')
    required = {
        'id', 'image', 'image_digest', 'socket_name',
        'cpu_millis', 'memory_bytes', 'pids', 'writable_bytes',
    }
    if not required.issubset(service):
        raise ValueError('client service metadata is incomplete')
    _validate_client_service_token(service['id'], 'id')
    _validate_client_service_token(service['socket_name'], 'socket name')
    _validate_client_service_image(service['image'])
    if not isinstance(service['image_digest'], str) or not re.fullmatch(
            r'sha256:[0-9a-f]{64}', service['image_digest']):
        raise ValueError('invalid client service image digest')
    for field, minimum, maximum in (
        ('cpu_millis', 1, 4000),
        ('memory_bytes', 64 * 1024 * 1024, 2 * 1024 * 1024 * 1024),
        ('pids', 1, 256),
    ):
        value = service[field]
        if isinstance(value, bool) or not isinstance(value, int) or not minimum <= value <= maximum:
            raise ValueError(f'client service {field} is outside the bounded range')
    writable_bytes = service['writable_bytes']
    if isinstance(writable_bytes, bool) or not isinstance(writable_bytes, int) or not 0 <= writable_bytes <= 512 * 1024 * 1024:
        raise ValueError('client service writable_bytes is outside the bounded range')
    if 'local_inference' in seen and service.get('model_id') is None:
        raise ValueError('local_inference requires an explicit model identity and digest')
    _validate_client_service_model_identity(service)


def _validate_addon_manifest_metadata(manifest, expected):
    """Validate signed addon metadata against the server inventory contract."""
    if not isinstance(manifest, dict) or manifest.get('schema_version') != 1:
        raise ValueError('unsupported addon manifest schema')
    if manifest.get('kind') != 'client_extension' or manifest.get('client_api_version') != ADDON_API_VERSION:
        raise ValueError('unsupported client addon API version or kind')
    addon_id = manifest.get('id')
    if not isinstance(addon_id, str) or not ADDON_ID_RE.fullmatch(addon_id):
        raise ValueError('invalid addon id')
    if addon_id != expected.get('id') or manifest.get('version') != expected.get('version'):
        raise ValueError('addon package does not match the server inventory')
    if manifest.get('server_entrypoint') is not None:
        raise ValueError('client addon contains a server entrypoint')
    entrypoint = manifest.get('client_entrypoint')
    digest = manifest.get('client_sha256')
    if not isinstance(entrypoint, str) or not entrypoint.startswith('client/'):
        raise ValueError('invalid addon entrypoint')
    if not isinstance(digest, str) or not re.fullmatch(r'[0-9a-fA-F]{64}', digest):
        raise ValueError('invalid addon entrypoint digest')
    if digest.lower() != str(expected.get('client_sha256', '')).lower():
        raise ValueError('addon package digest does not match inventory')
    _validate_client_extension_capabilities(manifest)
    return entrypoint, digest


def _verify_addon_manifest_signature(manifest_path, signature_path):
    """Verify detached manifest bytes with the configured addon public key."""
    _read_real_file(signature_path, MAX_ADDON_SIGNATURE_BYTES)
    public_key = addon_public_key_path()
    try:
        public_key_bytes = _read_real_file(public_key, 64 * 1024)
    except (OSError, ValueError):
        raise ValueError('addon signing public key is unavailable')
    temporary_key = None
    try:
        descriptor, temporary_name = tempfile.mkstemp(prefix='.addon-key-', suffix='.pub')
        temporary_key = Path(temporary_name)
        with os.fdopen(descriptor, 'wb') as handle:
            handle.write(public_key_bytes)
        os.chmod(temporary_key, 0o600)
        result = subprocess.run(
            ['openssl', 'pkeyutl', '-verify', '-rawin', '-pubin', '-inkey', str(temporary_key),
             '-sigfile', str(signature_path), '-in', str(manifest_path)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=10,
            check=False,
        )
    finally:
        if temporary_key is not None:
            try:
                temporary_key.unlink()
            except FileNotFoundError:
                pass
    if result.returncode != 0:
        raise ValueError('addon manifest signature verification failed')


def _verify_cached_addon(target, active, expected):
    """Revalidate persisted addon files before accepting verified_cached."""
    if set(active) != {'id', 'version', 'client_sha256', 'entrypoint'}:
        raise ValueError('addon cache metadata is invalid')
    manifest_path = target / 'manifest.json'
    signature_path = target / 'manifest.sig'
    manifest_bytes = _read_real_file(manifest_path, MAX_ADDON_MANIFEST_BYTES)
    try:
        manifest = _parse_addon_manifest(manifest_bytes)
    except (UnicodeError, ValueError, json.JSONDecodeError):
        raise ValueError('addon cache manifest is invalid')
    entrypoint, digest = _validate_addon_manifest_metadata(manifest, expected)
    if (active['id'] != expected['id'] or active['version'] != expected['version'] or
            str(active['client_sha256']).lower() != expected['client_sha256'].lower() or
            active['entrypoint'] != entrypoint):
        raise ValueError('addon cache metadata does not match the signed manifest')
    client_path = target / entrypoint
    client_bytes = _read_real_file(client_path, MAX_ADDON_MEMBER_BYTES)
    if hashlib.sha256(client_bytes).hexdigest().lower() != digest.lower():
        raise ValueError('addon entrypoint SHA-256 verification failed')
    _verify_addon_manifest_signature(manifest_path, signature_path)
    return entrypoint


def _atomic_exchange(left, right):
    """Atomically exchange two same-filesystem paths on Linux."""
    if sys.platform != 'linux':
        raise OSError('atomic directory exchange is unavailable')
    libc = ctypes.CDLL(None, use_errno=True)
    renameat2 = getattr(libc, 'renameat2', None)
    if renameat2 is None:
        raise OSError('atomic directory exchange is unavailable')
    renameat2.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    renameat2.restype = ctypes.c_int
    result = renameat2(-100, os.fsencode(left), -100, os.fsencode(right), 0x2)
    if result != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))


def addon_public_key_path():
    return Path(os.environ.get(
        'SCREENTRA_CAST_ADDON_SIGNING_PUBLIC_KEY',
        '/etc/screentra-cast/addon-signing.pub',
    ))


def _safe_addon_member(name):
    normalized = posixpath.normpath(name)
    if normalized in ('.', '') or normalized.startswith('/') or normalized.startswith('../') or '/../' in normalized:
        raise ValueError('addon package contains an unsafe path')
    if normalized not in ('manifest.json', 'manifest.sig') and not normalized.startswith('client/'):
        raise ValueError('addon package contains an unexpected member')
    return normalized


def _parse_addon_manifest(manifest_bytes):
    def reject_duplicate_fields(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError('addon manifest contains duplicate JSON fields')
            result[key] = value
        return result

    try:
        value = json.loads(
            manifest_bytes.decode('utf-8'),
            object_pairs_hook=reject_duplicate_fields,
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError()),
        )
    except (UnicodeDecodeError, json.JSONDecodeError, ValueError) as exc:
        raise ValueError('addon manifest is not valid JSON') from exc
    if not isinstance(value, dict):
        raise ValueError('addon manifest must be an object')
    return value


def _extract_verified_addon_package(package_bytes, expected, staging_parent=None):
    if len(package_bytes) > MAX_ADDON_PACKAGE_BYTES:
        raise ValueError('addon package exceeds the client limit')
    staging = Path(tempfile.mkdtemp(
        prefix='.addon-verify-',
        dir=os.fspath(staging_parent) if staging_parent is not None else None,
    ))
    try:
        with tarfile.open(fileobj=io.BytesIO(package_bytes), mode='r:gz') as archive:
            seen = set()
            extracted_bytes = 0
            for index, member in enumerate(archive):
                if index >= 64:
                    raise ValueError('addon package contains too many members')
                name = _safe_addon_member(member.name)
                if name in seen:
                    raise ValueError('addon package contains duplicate members')
                seen.add(name)
                if member.isdir():
                    continue
                if not member.isfile() or member.size > MAX_ADDON_MEMBER_BYTES:
                    raise ValueError('addon package contains an unsupported or oversized file')
                source = archive.extractfile(member)
                if source is None:
                    raise ValueError('addon package member cannot be read')
                target = staging / name
                target.parent.mkdir(parents=True, exist_ok=True)
                member_bytes = source.read(member.size + 1)
                if len(member_bytes) != member.size:
                    raise ValueError('addon package member size changed while reading')
                extracted_bytes += len(member_bytes)
                if extracted_bytes > MAX_ADDON_EXTRACTED_BYTES:
                    raise ValueError('addon package extracted data exceeds the client limit')
                target.write_bytes(member_bytes)
        manifest_path = staging / 'manifest.json'
        signature_path = staging / 'manifest.sig'
        try:
            manifest_bytes = _read_real_file(manifest_path, MAX_ADDON_MANIFEST_BYTES)
            _read_real_file(signature_path, MAX_ADDON_SIGNATURE_BYTES)
        except (OSError, ValueError) as exc:
            raise ValueError('addon package is missing or redirects its metadata') from exc
        manifest = _parse_addon_manifest(manifest_bytes)
        entrypoint, digest = _validate_addon_manifest_metadata(manifest, expected)
        client_path = staging / entrypoint
        try:
            client_bytes = _read_real_file(client_path, MAX_ADDON_MEMBER_BYTES)
        except (OSError, ValueError) as exc:
            raise ValueError('addon entrypoint is missing or redirects its content') from exc
        if hashlib.sha256(client_bytes).hexdigest().lower() != digest.lower():
            raise ValueError('addon entrypoint SHA-256 verification failed')
        _verify_addon_manifest_signature(manifest_path, signature_path)
        return staging, manifest, entrypoint
    except Exception:
        shutil.rmtree(staging, ignore_errors=True)
        raise


def _publish_verified_addon(target, staging, active_path, active_text):
    """Publish a verified directory with rollback-safe active metadata."""
    _ensure_real_directory(target.parent)
    _ensure_real_directory(staging)
    target_exists = _path_exists(target)
    if target_exists:
        _ensure_real_directory(target)
    old_active = _read_real_file(active_path) if _path_exists(active_path) else None
    try:
        if target_exists:
            _atomic_exchange(staging, target)
        else:
            os.replace(staging, target)
        _atomic_write_text(active_path, active_text)
    except Exception:
        try:
            if target_exists:
                _atomic_exchange(staging, target)
            elif _path_exists(target):
                _ensure_real_directory(target)
                shutil.rmtree(target)
            if old_active is None:
                if _path_exists(active_path):
                    _require_real_file(active_path)
                    Path(active_path).unlink()
            else:
                _atomic_write_text(active_path, old_active.decode('utf-8'))
        finally:
            if _path_exists(staging):
                _ensure_real_directory(staging)
                shutil.rmtree(staging)
        raise
    if _path_exists(staging):
        _ensure_real_directory(staging)
        shutil.rmtree(staging)


def fetch_addon_bytes(server, client_id, addon_id):
    url = (server.rstrip('/') + '/api/clients/' + quote(client_id, safe='') +
           '/addons/' + quote(addon_id, safe='') + '/package')
    req = urllib.request.Request(url, headers=client_auth_headers())
    with urlopen_ripley(req, timeout=20) as response:
        package = response.read(MAX_ADDON_PACKAGE_BYTES + 1)
    if len(package) > MAX_ADDON_PACKAGE_BYTES:
        raise ValueError('addon package exceeds the client limit')
    return package


def client_capability_status():
    """Report local capability observations without enabling any service."""
    camera_nodes = sorted(Path('/dev').glob('video*'))
    microphone_nodes = sorted(Path('/dev/snd').glob('pcm*C*D*c')) if Path('/dev/snd').is_dir() else []
    return [
        {
            'id': 'render_only',
            'state': 'available',
            'detail': 'Built-in declarative renderer is available',
        },
        {
            'id': 'camera_capture',
            'state': 'available' if camera_nodes else 'unavailable',
            'detail': ('Detected local video device' if camera_nodes
                       else 'No local video capture device detected'),
        },
        {
            'id': 'microphone_capture',
            'state': 'available' if microphone_nodes else 'unavailable',
            'detail': ('Detected local ALSA capture device' if microphone_nodes
                       else 'No local ALSA capture device detected'),
        },
        {
            'id': 'local_inference',
            'state': 'disabled',
            'detail': 'Signed client inference service is not enabled',
        },
        {
            'id': 'client_service',
            'state': 'disabled',
            'detail': 'Trusted client service runtime is not enabled',
        },
    ]


def sync_client_addons(server, client_id, cache_dir):
    """Fetch and verify enabled addon packages without executing their code."""
    status_path = Path(cache_dir) / 'addon-status.json'
    status = {
        'at': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()),
        'addons': [],
        'capabilities': client_capability_status(),
        # No trusted client supervisor is enabled yet. Keep this explicit so a
        # missing service report cannot be mistaken for a running service.
        'services': [],
    }
    try:
        url = server.rstrip('/') + '/api/clients/' + quote(client_id, safe='') + '/addons'
        req = urllib.request.Request(url, headers=client_auth_headers())
        with urlopen_ripley(req, timeout=10) as response:
            inventory = _parse_server_json(
                _read_bounded_response(response, MAX_JSON_FILE_BYTES)
            )
        addons = inventory.get('addons') if isinstance(inventory, dict) else None
        if not isinstance(addons, list):
            raise ValueError('server returned an invalid addon inventory')
    except Exception:
        status['error'] = GENERIC_INVENTORY_ERROR
        _write_status_report(status_path, status)
        return status

    validated = []
    try:
        for expected in addons:
            if not isinstance(expected, dict) or not ADDON_ID_RE.fullmatch(str(expected.get('id', ''))):
                raise ValueError('invalid addon inventory entry')
            version = _validate_addon_version(expected.get('version'))
            if expected.get('client_api_version') != ADDON_API_VERSION:
                raise ValueError('unsupported addon API version')
            if not isinstance(expected.get('client_sha256'), str) or not re.fullmatch(
                    r'[0-9a-fA-F]{64}', expected['client_sha256']):
                raise ValueError('invalid addon inventory digest')
            validated.append((expected, version))
    except Exception:
        for expected in addons:
            item_status = {}
            if isinstance(expected, dict) and ADDON_ID_RE.fullmatch(str(expected.get('id', ''))):
                item_status['id'] = expected['id']
            item_status.update({'state': 'failed', 'error': GENERIC_ADDON_ERROR})
            status['addons'].append(item_status)
        status['error'] = GENERIC_INVENTORY_ERROR
        _write_status_report(status_path, status)
        return status

    addon_root = Path(os.environ.get('RIPLEY_CLIENT_ADDONS_DIR', str(Path(cache_dir).parent / 'addons')))
    desired_ids = {expected['id'] for expected, _ in validated}
    try:
        _ensure_real_directory(addon_root, create=True)
    except Exception:
        for expected, version in validated:
            status['addons'].append({
                'id': expected['id'], 'version': version,
                'state': 'failed', 'error': GENERIC_ADDON_ERROR,
            })
        status['error'] = GENERIC_ADDON_ERROR
        _write_status_report(status_path, status)
        return status

    for expected, version in validated:
        item_status = {'id': expected['id'], 'version': version}
        try:
            id_dir = addon_root / expected['id']
            if _path_exists(id_dir):
                _ensure_real_directory(id_dir)
            target = id_dir / version
            if _path_exists(target):
                _ensure_real_directory(target)
            active_path = id_dir / 'active.json'
            active = _read_cache_json(active_path, {}) if _path_exists(id_dir) else {}
            target_exists = _path_exists(target)
            if target_exists:
                if (not isinstance(active, dict) or active.get('id') != expected['id'] or
                        active.get('version') != version or
                        str(active.get('client_sha256', '')).lower() != expected['client_sha256'].lower()):
                    item_status.update({'state': 'failed', 'error': GENERIC_ADDON_ERROR})
                    status['addons'].append(item_status)
                    continue
            cached_entrypoint = active.get('entrypoint')
            if cached_entrypoint is not None:
                if not isinstance(cached_entrypoint, str) or not cached_entrypoint.startswith('client/'):
                    raise ValueError('addon cache entrypoint is unsafe')
                if _safe_addon_member(cached_entrypoint) != cached_entrypoint:
                    raise ValueError('addon cache entrypoint is unsafe')
            cached_file = target / cached_entrypoint if cached_entrypoint and _path_exists(target) else None
            if (active.get('id') == expected['id'] and active.get('version') == version and
                    str(active.get('client_sha256', '')).lower() == expected['client_sha256'].lower() and
                    cached_file is not None):
                try:
                    _verify_cached_addon(target, active, expected)
                except Exception:
                    item_status.update({'state': 'failed', 'error': GENERIC_ADDON_ERROR})
                    status['addons'].append(item_status)
                    continue
                item_status.update({'state': 'verified_cached', 'entrypoint': cached_entrypoint})
                status['addons'].append(item_status)
                continue

            package = fetch_addon_bytes(server, client_id, expected['id'])
            staging, manifest, entrypoint = _extract_verified_addon_package(
                package, expected, staging_parent=addon_root)
            if manifest['version'] != version:
                raise ValueError('addon package version changed during verification')
            _validate_client_extension_capabilities(manifest)
            _ensure_real_directory(id_dir, create=True)
            if _path_exists(target):
                _ensure_real_directory(target)
            _publish_verified_addon(
                target,
                staging,
                active_path,
                json.dumps({
                    'id': manifest['id'], 'version': manifest['version'],
                    'client_sha256': manifest['client_sha256'],
                    'entrypoint': entrypoint,
                }, indent=2),
            )
            item_status.update({'state': 'verified', 'entrypoint': entrypoint})
        except Exception:
            item_status.update({'state': 'failed', 'error': GENERIC_ADDON_ERROR})
        status['addons'].append(item_status)

    if len(desired_ids) == len(validated):
        for child in addon_root.iterdir():
            if child.is_symlink() or not child.is_dir() or not ADDON_ID_RE.fullmatch(child.name) or child.name in desired_ids:
                continue
            active_path = child / 'active.json'
            if not _path_exists(active_path):
                continue
            try:
                _ensure_real_directory(child)
                _require_real_file(active_path)
                shutil.rmtree(child)
            except Exception:
                continue
    _write_status_report(status_path, status)
    return status


FONT_SYNC_MAX_FONTS = 200
FONT_SYNC_MAX_BYTES = 8 * 1024 * 1024
FONT_FILENAME_RE = re.compile(r'^[A-Za-z0-9_-]{1,96}-[0-9]{3}\.woff2$')
FONT_FAMILY_RE = re.compile(r'^[A-Za-z0-9 _-]{1,96}$')


def sync_installed_fonts(server, cache_dir):
    """Offline-first (0.1.13): mirror the server's installed Google Fonts into the client cache.

    Lists /api/fonts/installed, downloads new or changed woff2 files (verified against the server's SHA-256),
    removes fonts the server no longer has, and writes fonts/manifest.json for the cached renderer, which
    generates an @font-face rule for every synced font.  On any network error the existing cache is kept.
    """
    fonts_dir = Path(cache_dir) / 'fonts'
    if not _ensure_real_directory(fonts_dir, create=True):
        return {'error': 'fonts cache directory is not a real directory'}
    req = urllib.request.Request(server.rstrip('/') + '/api/fonts/installed', headers=client_auth_headers())
    with urlopen_ripley(req, timeout=10) as response:
        listing = json.loads(_read_bounded_response(response, 512 * 1024))
    if not isinstance(listing, list):
        return {'error': 'unexpected font listing'}
    manifest_path = fonts_dir / 'manifest.json'
    previous = {f.get('filename'): f for f in (_read_cache_json(manifest_path, {}).get('fonts') or []) if isinstance(f, dict)}
    synced, errors = [], []
    for item in listing[:FONT_SYNC_MAX_FONTS]:
        if not isinstance(item, dict):
            continue
        filename = str(item.get('filename') or '')
        family = str(item.get('family') or '')
        sha = str(item.get('sha256') or '').lower()
        try:
            weight = int(item.get('weight') or 400)
        except (TypeError, ValueError):
            continue
        if not FONT_FILENAME_RE.match(filename) or not FONT_FAMILY_RE.match(family) or not (100 <= weight <= 900):
            continue
        if not re.fullmatch(r'[0-9a-f]{64}', sha):
            continue  # older servers do not publish a digest; nothing to verify against
        target = fonts_dir / filename
        have = previous.get(filename)
        if have and have.get('sha256') == sha and target.is_file() and not target.is_symlink():
            synced.append(have)
            continue
        try:
            freq = urllib.request.Request(server.rstrip('/') + '/uploads/fonts/' + quote(filename), headers=client_auth_headers())
            with urlopen_ripley(freq, timeout=20) as response:
                data = response.read(FONT_SYNC_MAX_BYTES + 1)
            if not isinstance(data, (bytes, bytearray)) or len(data) > FONT_SYNC_MAX_BYTES:
                raise ValueError('font exceeds its size bound')
            if hashlib.sha256(data).hexdigest() != sha:
                raise ValueError('sha256 mismatch')
            tmp = fonts_dir / (filename + '.tmp')
            with open(tmp, 'wb') as fh:
                fh.write(data)
            os.chmod(tmp, 0o644)
            os.replace(tmp, target)
            synced.append({'family': family, 'weight': weight, 'filename': filename, 'sha256': sha})
        except Exception as error:
            errors.append(f'{filename}: {error}')
            if have and target.is_file():
                synced.append(have)
    keep = {f['filename'] for f in synced}
    for entry in fonts_dir.iterdir():
        if entry.name.endswith('.woff2') and entry.name not in keep and entry.is_file():
            try:
                entry.unlink()
            except OSError:
                pass
    _atomic_write_text_if_changed(manifest_path, json.dumps({'fonts': synced}, indent=1, sort_keys=True), 0o644)
    return {'fonts': len(synced), 'errors': errors[:5]}


KIOSK_CONTROL_DIR = Path('/run/screentra-cast/control')


def request_kiosk_restart(index=0):
    """Restart screentra-cast-kiosk@<index>: a request file for the root path unit (works under
    NoNewPrivileges), falling back to the narrowly scoped sudo rule on older installs."""
    index = int(index)
    if not 0 <= index <= 7:
        raise ValueError('display index out of range')
    try:
        if KIOSK_CONTROL_DIR.is_dir() and not KIOSK_CONTROL_DIR.is_symlink():
            (KIOSK_CONTROL_DIR / f'restart-kiosk@{index}').write_text('1')
            return
    except OSError:
        pass
    subprocess.run(['sudo', '-n', 'systemctl', 'restart', f'screentra-cast-kiosk@{index}.service'], check=True, timeout=15)


def post_addon_status(server, client_id, status):
    validate_status_report(status)
    url = server.rstrip('/') + '/api/clients/' + quote(client_id, safe='') + '/addons/status'
    request = urllib.request.Request(
        url,
        data=json.dumps(status).encode('utf-8'),
        headers={'Content-Type': 'application/json', **client_auth_headers()},
        method='POST',
    )
    try:
        with urlopen_ripley(request, timeout=10) as response:
            return response.status == 200
    except urllib.error.HTTPError as error:
        if error.code in (401, 404, 429):
            return False
        raise


def _reject_duplicate_json_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('server JSON contains duplicate fields')
        result[key] = value
    return result


def _parse_server_json(text):
    try:
        return json.loads(
            text,
            object_pairs_hook=_reject_duplicate_json_keys,
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError()),
        )
    except (TypeError, ValueError, UnicodeError) as exc:
        raise ValueError('server response is not valid JSON') from exc


def _parse_command_response(text):
    if not isinstance(text, str) or len(text.encode('utf-8')) > MAX_COMMAND_RESPONSE_BYTES:
        raise ValueError('server command response exceeds its bound')
    result = _parse_server_json(text)
    if result is not None and not isinstance(result, dict):
        raise ValueError('server command response must be an object or null')
    return result


def poll_command(server, client_id, client_token):
    url = server.rstrip('/') + '/api/clients/' + quote(client_id, safe='') + '/command'
    try:
        req = urllib.request.Request(url, headers=client_auth_headers(client_token))
        with urlopen_ripley(req, timeout=5) as r:
            data = _read_bounded_response(r, MAX_COMMAND_RESPONSE_BYTES)
            return _parse_command_response(data)
    except urllib.error.HTTPError as e:
        if e.code in (401, 404, 429):
            return None
        raise
    except Exception:
        return None


def ack_command(server, client_id):
    url = server.rstrip('/') + '/api/clients/' + quote(client_id, safe='') + '/command/ack'
    try:
        req = urllib.request.Request(url, headers=client_auth_headers(), method='POST')
        with urlopen_ripley(req, timeout=5) as r:
            return _read_bounded_response(r, MAX_TEXT_RESPONSE_BYTES)
    except Exception as e:
        print(f'ack failed: {e}', flush=True)
        return None


def preserve_command_id(result, command=None):
    """Keep an optional command_id on the result so the server can correlate it."""
    if not isinstance(result, dict):
        return result
    preserved = dict(result)
    command_id = preserved.get('command_id')
    if not command_id and isinstance(command, dict):
        command_id = command.get('command_id')
    if isinstance(command_id, str):
        command_id = command_id.strip()
        if command_id and len(command_id.encode('utf-8')) <= 128 and not any(
                ord(char) < 32 or ord(char) == 127 for char in command_id):
            preserved['command_id'] = command_id
        else:
            preserved.pop('command_id', None)
    elif 'command_id' in preserved and command_id is not None:
        preserved.pop('command_id', None)
    return preserved


def write_pending_command(command, cache_dir):
    pending_path = Path(cache_dir) / 'pending-command.json'
    _ensure_real_directory(pending_path.parent, create=True)
    pending = dict(command) if isinstance(command, dict) else command
    if isinstance(pending, dict):
        pending = preserve_command_id(pending, command)
        action = pending.get('action')
        if action in ('pull_logs', 'clear_cache') and action not in SUPPORTED_REMOTE_ACTIONS:
            raise ValueError(f'unsupported remote action: {action}')
    _atomic_write_text(pending_path, json.dumps(pending, indent=2))
    print(f'pending command written: {command.get("action")}', flush=True)
    try:
        import subprocess, shutil
        if shutil.which('systemctl'):
            subprocess.run(['systemctl', '--user', 'start', 'screentra-client-actor.service'], timeout=10)
    except Exception as e:
        print(f'actor start skipped/failed: {e}', flush=True)




def read_command_result(cache_dir):
    result_path = Path(cache_dir) / 'command-result.json'
    if not result_path.exists():
        return None, None
    try:
        return _read_json_file(result_path, None), result_path
    except Exception as e:
        print(f'bad command-result.json: {e}', flush=True)
        try: result_path.unlink()
        except Exception: pass
        return None, None


def _preserve_cached_layout_on_empty_config(cache_dir, config_path, data):
    """Keep the last good assignment when the server reports no layout."""
    marker_path = Path(cache_dir) / 'unassigned-layout-confirmation.json'
    if data.get('layout') is not None:
        try:
            marker_path.unlink()
        except FileNotFoundError:
            pass
        return False
    previous = _read_cache_json(config_path, {})
    previous_layout_id = previous.get('assigned_layout_id') if isinstance(previous, dict) else None
    if not previous_layout_id:
        return False
    # If the server still reports an assignment but cannot return its layout,
    # never replace a usable cached layout with the no-layout screen.
    if data.get('assigned_layout_id') is not None:
        return True
    if PRESERVE_CACHED_LAYOUT_ON_UNASSIGNED:
        return True
    now = time.time()
    marker = _read_cache_json(marker_path, {})
    try:
        first_seen = float(marker.get('first_seen', 0))
    except (TypeError, ValueError):
        first_seen = 0
    if marker.get('layout_id') != previous_layout_id or first_seen <= 0:
        _atomic_write_text(marker_path, json.dumps({'layout_id': previous_layout_id, 'first_seen': now}))
        return True
    if now - first_seen < 120:
        return True
    try:
        marker_path.unlink()
    except FileNotFoundError:
        pass
    return False


def _config_cache_path(cache_dir, display_index):
    return Path(cache_dir, 'client-config.json' if display_index == 0 else f'display-config-{display_index}.json')


def _config_etag_path(cache_dir, display_index):
    return Path(cache_dir, 'client-config.etag' if display_index == 0 else f'display-config-{display_index}.etag')


def _read_cached_etag(cache_dir, display_index):
    path = _config_etag_path(cache_dir, display_index)
    try:
        value = path.read_text(encoding='utf-8').strip()
    except (OSError, UnicodeError):
        return ''
    return value if value and len(value) <= 128 and '\n' not in value else ''


def _write_cached_etag(cache_dir, display_index, etag):
    if not etag:
        return
    _ensure_real_directory(Path(cache_dir), create=True)
    _atomic_write_text(_config_etag_path(cache_dir, display_index), etag.strip() + '\n')


def _response_etag(response):
    headers = getattr(response, 'headers', None)
    if headers is None:
        return ''
    getter = getattr(headers, 'get', None)
    if not callable(getter):
        return ''
    value = getter('ETag') or getter('Etag') or getter('etag') or ''
    return str(value).strip()


def _cached_config_body(cache_dir, display_index):
    try:
        cached = _read_cache_json(_config_cache_path(cache_dir, display_index), None)
    except (OSError, UnicodeError, ValueError, json.JSONDecodeError):
        return None
    return cached if isinstance(cached, dict) else None


def fetch_config(server, client_id, cache_dir, display_index=0, config_pattern='assigned-layout-display-{index}.json'):
    url = server.rstrip('/') + '/api/clients/' + quote(client_id, safe='') + '/displays/' + str(display_index) + '/config'
    try:
        headers = dict(client_auth_headers())
        cached_etag = _read_cached_etag(cache_dir, display_index)
        cached_body = _cached_config_body(cache_dir, display_index)
        if cached_etag and cached_body is not None:
            headers['If-None-Match'] = cached_etag
        req = urllib.request.Request(url, headers=headers)
        data = None
        response_etag = ''
        try:
            with urlopen_ripley(req, timeout=10) as r:
                status = getattr(r, 'status', None) or getattr(r, 'code', 200)
                response_etag = _response_etag(r)
                if status == 304:
                    data = cached_body
                else:
                    data = _parse_server_json(_read_bounded_response(r, MAX_JSON_FILE_BYTES))
        except urllib.error.HTTPError as error:
            if error.code == 304:
                data = cached_body
                response_etag = _response_etag(error)
            else:
                raise
        if data is None:
            raise ValueError('config cache is empty after 304')
        # Preserve theme (set by heartbeat from local config, sent to server)
        # so it survives across config sync cycles.
        prev_path = Path(cache_dir, 'client-config.json')
        try:
            prev = _read_json_file(prev_path, {})
            if prev.get('theme'):
                data['theme'] = prev['theme']
        except Exception:
            pass
        _ensure_real_directory(Path(cache_dir), create=True)
        config_path = Path(cache_dir, 'client-config.json' if display_index == 0 else f'display-config-{display_index}.json')
        preserve_cached_layout = _preserve_cached_layout_on_empty_config(cache_dir, config_path, data)
        config_text = None if preserve_cached_layout else json.dumps(data, indent=2)
        comparable = dict(data) if isinstance(data, dict) else data
        if isinstance(comparable, dict):
            comparable.pop('server_time', None)
        try:
            previous = _read_cache_json(config_path, {})
            if isinstance(previous, dict):
                previous_comparable = dict(previous)
                previous_comparable.pop('server_time', None)
                if previous_comparable == comparable:
                    config_text = None
        except (OSError, UnicodeError, ValueError, json.JSONDecodeError):
            pass
        if config_text is not None:
            _atomic_write_text_if_changed(config_path, config_text)
        if _emergency is not None and isinstance(data, dict):
            try:
                _emergency.apply_config(cache_dir, data, display_index=display_index)
            except Exception as emergency_error:
                print(f'emergency cache update failed: {emergency_error}', flush=True)
        if response_etag:
            _write_cached_etag(cache_dir, display_index, response_etag)
        elif cached_etag:
            _write_cached_etag(cache_dir, display_index, cached_etag)
        target = config_pattern.format(index=display_index)
        if data.get('layout') is not None:
            # backwards-compat: also write the canonical index=0 name
            _atomic_write_text_if_changed(Path(cache_dir, target), json.dumps(data['layout'], indent=2))
            if display_index == 0:
                _atomic_write_text_if_changed(Path(cache_dir, 'assigned-layout.json'), json.dumps(data['layout'], indent=2))
        elif not preserve_cached_layout:
            for stale in [Path(cache_dir, target), Path(cache_dir, 'assigned-layout.json') if display_index == 0 else None]:
                if stale is None: continue
                try: stale.unlink()
                except FileNotFoundError: pass
        return data
    except Exception as e:
        print(f'config sync failed: {e}', flush=True)
        return None


def fetch_all_displays(server, client_id, cache_dir, display_count, config_pattern, start_index=0):
    """Fetch per-display config and populate cache/assigned-layout-display-N.json."""
    for idx in range(start_index, display_count):
        fetch_config(server, client_id, cache_dir, display_index=idx, config_pattern=config_pattern)


def fetch_admin_users(server, client_id, cache_dir):
    """Sync server users for the local admin login.

    Server users are cached for authenticated local administration; without
    that cache the local admin login remains unprovisioned.
    """
    url = server.rstrip('/') + '/api/clients/' + quote(client_id, safe='') + '/admin-users'
    try:
        req = urllib.request.Request(url, headers=client_auth_headers())
        with urlopen_ripley(req, timeout=10) as r:
            data = _parse_server_json(_read_bounded_response(r, MAX_JSON_FILE_BYTES))
        users = data.get('users') or []
        if users:
            target = Path(cache_dir).parent / 'admin-users.json'
            _ensure_real_directory(target.parent, create=True)
            admin_text = json.dumps(data, indent=2)
            comparable = dict(data)
            comparable.pop('synced_at', None)
            try:
                previous = _read_cache_json(target, {})
                if isinstance(previous, dict):
                    previous_comparable = dict(previous)
                    previous_comparable.pop('synced_at', None)
                    if previous_comparable == comparable:
                        admin_text = None
            except (OSError, UnicodeError, ValueError, json.JSONDecodeError):
                pass
            if admin_text is not None:
                _atomic_write_text_if_changed(target, admin_text)
            print(f'admin users synced: {len(users)}', flush=True)
            return data
        return None
    except Exception as e:
        print(f'admin user sync failed: {e}', flush=True)
        return None

def post(server, data):
    url = server.rstrip('/') + '/api/clients/register'
    payload = dict(data)
    token = client_auth_token()
    if token:
        payload.setdefault('client_auth_token', token)
    req = urllib.request.Request(
        url,
        data=json.dumps(payload).encode(),
        headers={'Content-Type': 'application/json', **client_auth_headers()},
        method='POST',
    )
    with urlopen_ripley(req, timeout=10) as r:
        return r.status, _read_bounded_response(r, MAX_TEXT_RESPONSE_BYTES)


CHECKIN_SLEEP_MIN_SECONDS = 5
CHECKIN_SLEEP_MAX_SECONDS = 3600
LOCAL_CHECKIN_JITTER_FRACTION = 0.15
FAILURE_BACKOFF_JITTER_FRACTION = 0.20
FAILURE_BACKOFF_MAX_SHIFT = 10


def clamp_checkin_seconds(value, minimum=CHECKIN_SLEEP_MIN_SECONDS, maximum=CHECKIN_SLEEP_MAX_SECONDS):
    try:
        seconds = int(value)
    except (TypeError, ValueError):
        return None
    if seconds < minimum:
        return minimum
    if seconds > maximum:
        return maximum
    return seconds


def parse_next_checkin_seconds(payload):
    """Return a clamped server interval, or None when the field is missing/invalid."""
    if not isinstance(payload, dict):
        return None
    raw = payload.get('next_checkin_seconds')
    if raw is None or isinstance(raw, bool):
        return None
    try:
        number = float(raw)
    except (TypeError, ValueError):
        return None
    if not math.isfinite(number) or number <= 0:
        return None
    return clamp_checkin_seconds(int(round(number)))


def jittered_seconds(base, fraction, rng=None, minimum=1, maximum=CHECKIN_SLEEP_MAX_SECONDS):
    rng = rng or random
    try:
        interval = float(base)
    except (TypeError, ValueError):
        interval = 30.0
    if not math.isfinite(interval) or interval <= 0:
        interval = 30.0
    span = interval * float(fraction)
    jittered = interval + rng.uniform(-span, span)
    seconds = int(round(jittered))
    if seconds < minimum:
        seconds = minimum
    if seconds > maximum:
        seconds = maximum
    return seconds


def failure_backoff_seconds(base_interval, consecutive_failures, rng=None):
    failures = max(1, int(consecutive_failures or 1))
    try:
        base = max(1, int(base_interval))
    except (TypeError, ValueError):
        base = 30
    shift = min(failures - 1, FAILURE_BACKOFF_MAX_SHIFT)
    raw = min(CHECKIN_SLEEP_MAX_SECONDS, base * (2 ** shift))
    return jittered_seconds(
        raw,
        FAILURE_BACKOFF_JITTER_FRACTION,
        rng=rng,
        minimum=1,
        maximum=CHECKIN_SLEEP_MAX_SECONDS,
    )


NEXT_CHANGE_WAKE_FLOOR_SECONDS = 5
NEXT_CHANGE_WAKE_SKEW_SECONDS = 1


def parse_next_change_at(payload):
    """Return an aware UTC datetime from ``next_change_at``, or None."""
    if not isinstance(payload, dict):
        return None
    raw = payload.get('next_change_at')
    if not isinstance(raw, str) or not raw.strip():
        return None
    text = raw.strip()
    if text.endswith('Z'):
        text = text[:-1] + '+00:00'
    try:
        parsed = datetime.fromisoformat(text)
    except ValueError:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return parsed.astimezone(timezone.utc)


def seconds_until_next_change(payload, now=None):
    """Seconds until ``next_change_at``, or None when the field is absent/invalid."""
    target = parse_next_change_at(payload)
    if target is None:
        return None
    current = now or datetime.now(timezone.utc)
    if current.tzinfo is None:
        current = current.replace(tzinfo=timezone.utc)
    delta = (target - current.astimezone(timezone.utc)).total_seconds() + NEXT_CHANGE_WAKE_SKEW_SECONDS
    if delta < NEXT_CHANGE_WAKE_FLOOR_SECONDS:
        return NEXT_CHANGE_WAKE_FLOOR_SECONDS
    return int(delta) if delta == int(delta) else int(delta) + 1


def next_heartbeat_sleep_seconds(
    register_payload,
    local_interval,
    consecutive_failures,
    checkin_ok,
    rng=None,
    config_payload=None,
    now=None,
):
    """Choose the sleep until the next check-in.

    Successful check-ins honor a valid server ``next_checkin_seconds``. Older
    servers fall back to the local ``--interval`` with mild jitter. Repeated
    failures use capped exponential backoff and reset on the next success.
    When player config includes ``next_change_at``, wake at that instant if it
    is sooner than the normal interval, with a floor so clock skew cannot
    hot-loop.
    """
    if checkin_ok:
        server_interval = parse_next_checkin_seconds(register_payload)
        if server_interval is None and isinstance(config_payload, dict):
            server_interval = parse_next_checkin_seconds(config_payload)
        if server_interval is not None:
            sleep_for = server_interval
        else:
            sleep_for = jittered_seconds(
                local_interval,
                LOCAL_CHECKIN_JITTER_FRACTION,
                rng=rng,
                minimum=1,
                maximum=CHECKIN_SLEEP_MAX_SECONDS,
            )
        wake_in = seconds_until_next_change(config_payload, now=now)
        if wake_in is None:
            wake_in = seconds_until_next_change(register_payload, now=now)
        if wake_in is not None and wake_in < sleep_for:
            return max(NEXT_CHANGE_WAKE_FLOOR_SECONDS, wake_in)
        return sleep_for
    return failure_backoff_seconds(local_interval, consecutive_failures, rng=rng)


def main():
    def _default_server():
        # Prefer the shared current-server file so a failover survives restart
        # even when systemd still has the original RIPLEY_SERVER_URL.
        shared = read_current_server(fallback=os.environ.get('RIPLEY_SERVER_URL'))
        if shared:
            return shared
        return None

    ap = argparse.ArgumentParser()
    ap.add_argument('--server', default=_default_server())
    ap.add_argument('--interval', type=int, default=int(os.environ.get('RIPLEY_HEARTBEAT_INTERVAL', '30')))
    ap.add_argument('--once', action='store_true')
    ap.add_argument('--client-id', default=os.environ.get('RIPLEY_CLIENT_ID'))
    ap.add_argument('--name', default=os.environ.get('RIPLEY_CLIENT_NAME'))
    ap.add_argument('--role', default=os.environ.get('RIPLEY_CLIENT_ROLE', 'player'))
    ap.add_argument('--version', default=os.environ.get('RIPLEY_CLIENT_VERSION', 'unknown'))  # release default: __SCREENTRA_RELEASE_VERSION__
    ap.add_argument('--active-layout-id', default=os.environ.get('RIPLEY_ACTIVE_LAYOUT_ID'))
    ap.add_argument('--cache-dir', default=os.environ.get('RIPLEY_CLIENT_CACHE_DIR', os.path.expanduser('~/.local/share/screentra-client/cache')))
    ap.add_argument('--max-displays', type=int, default=int(os.environ.get('RIPLEY_MAX_DISPLAYS', '4')))
    ap.add_argument('--render-base-port', type=int, default=int(os.environ.get('RIPLEY_RENDER_BASE_PORT', '3900')))
    ap.add_argument('--display-config-pattern', default=os.environ.get('RIPLEY_DISPLAY_CONFIG_PATTERN', 'assigned-layout-display-{index}.json'))

    args = ap.parse_args()
    cli_server = (args.server or '').strip() or None
    if cli_server:
        try:
            validate_server_url(cli_server)
        except Exception as error:
            ap.error(str(error))
    args.server = configured_server_url(cli_server=cli_server)
    if not args.server:
        args.server = wait_for_configured_server(cli_server=cli_server)
    try:
        parsed_server = validate_server_url(args.server)
        if parsed_server.scheme == 'https':
            tls_context()
    except Exception as error:
        ap.error(str(error))

    consecutive_failures = 0
    failover = CheckinFailoverState(args.server)
    args.server = failover.refresh_current_server(args.server)
    if _prefetch is not None:
        try:
            _prefetch.start_prefetch_worker(
                args.server,
                args.cache_dir,
                opener=urlopen_ripley,
                headers_fn=client_auth_headers,
            )
        except Exception as error:
            print(f'prefetch worker failed to start: {error}', flush=True)
    while True:
        previous_orientation = 'normal'
        try:
            previous_orientation = _read_json_file(Path(args.cache_dir) / 'client-config.json', {}).get('orientation', 'normal')
        except Exception:
            pass
        args.server = failover.refresh_current_server(args.server)
        maybe_run_watchdog_fallback(args)
        data = payload(args)
        data = failover.attach_failed_servers(data)
        register_response = None
        try:
            status, body = post(args.server, data)
            try:
                response = _parse_server_json(body)
                register_response = response
                server_theme = response.get('theme')
                if _emergency is not None and isinstance(response, dict) and 'emergency' in response:
                    try:
                        _emergency.apply_config(args.cache_dir, response, display_index=0)
                    except Exception as emergency_error:
                        print(f'emergency register update failed: {emergency_error}', flush=True)
                if server_theme in ('midnight', 'light', 'classic'):
                    theme_path = Path(args.cache_dir) / 'client-config.json'
                    try:
                        cached = _read_json_file(theme_path, {})
                    except Exception:
                        cached = {}
                    cached['theme'] = server_theme
                    _ensure_real_directory(theme_path.parent, create=True)
                    _atomic_write_text_if_changed(theme_path, json.dumps(cached, indent=2))
            except Exception:
                pass
        except urllib.error.HTTPError as e:
            status, body = 0, ''
            if e.code in (401, 409):
                # The client token never expires; the server only rejects it when it holds a different token for
                # this client ID (the player was reinstalled on the same machine) or the entry predates tokens.
                print(f'heartbeat rejected by the server ({e.code}): the server holds a different credential for '
                      f'client {data.get("client_id")!s}; delete this player on the server\'s Clients page so it '
                      'can register again', flush=True)
            else:
                print(f'heartbeat post failed: {e}', flush=True)
        except Exception as e:
            # A temporary server outage must not kill the heartbeat service.
            status, body = 0, ''
            print(f'heartbeat post failed: {e}', flush=True)
        if status == 200:
            args.server = failover.on_success(register_response)
            mark_update_heartbeat_ok(args.cache_dir, data.get('version'))
        else:
            args.server = failover.on_failure()
        if status == 200 and data.get('last_command_result') is not None:
            rp = Path(args.cache_dir) / 'command-result.json'
            try:
                rp.unlink()
                print('command-result.json uploaded and cleared', flush=True)
            except Exception:
                pass
        # Track previous layout assignment to detect changes.
        prev_layout_path = Path(args.cache_dir) / 'previous-layout-id.txt'
        try:
            previous_layout_id = _read_real_file(prev_layout_path, 4096).decode('utf-8').strip() or None
        except Exception:
            cached_previous = _read_json_file(Path(args.cache_dir) / 'client-config.json', {})
            previous_layout_id = cached_previous.get('assigned_layout_id') or None
        cfg = fetch_config(args.server, data['client_id'], args.cache_dir, display_index=0, config_pattern=args.display_config_pattern)
        if cfg is None:
            # A transient 429/network failure must not turn a valid cached
            # assignment into "No layout assigned" on the renderer.
            cached_cfg = _read_json_file(Path(args.cache_dir) / 'client-config.json', {})
            current_layout_id = cached_cfg.get('assigned_layout_id') or previous_layout_id
            current_orientation = cached_cfg.get('orientation', previous_orientation)
        else:
            current_layout_id = cfg.get('assigned_layout_id')
            current_orientation = cfg.get('orientation', previous_orientation)
        # Restart kiosk on layout assignment change (e.g. after server nudge or editor assign).
        if cfg and current_layout_id and current_layout_id != previous_layout_id:
            try:
                # Persist the observed assignment before restarting the kiosk.
                # The kiosk restart can restart this heartbeat service too; writing
                # afterward caused the same assignment to trigger repeatedly.
                _atomic_write_text_if_changed(prev_layout_path, current_layout_id)
                request_kiosk_restart(0)
                print(f'layout changed {previous_layout_id} -> {current_layout_id}; kiosk restarted', flush=True)
            except Exception as e:
                print(f'layout-change restart failed: {e}', flush=True)
        elif cfg and current_layout_id:
            _atomic_write_text_if_changed(prev_layout_path, current_layout_id or '')
        if cfg and current_orientation != previous_orientation:
            try:
                request_kiosk_restart(0)
                print(f'orientation changed {previous_orientation} -> {current_orientation}; kiosk restarted', flush=True)
            except Exception as e:
                print(f'orientation restart failed: {e}', flush=True)
        fetch_all_displays(args.server, data['client_id'], args.cache_dir, len(data.get('displays') or []), args.display_config_pattern, start_index=1)
        if _prefetch is not None:
            try:
                _prefetch.start_prefetch_worker(
                    args.server,
                    args.cache_dir,
                    opener=urlopen_ripley,
                    headers_fn=client_auth_headers,
                )
                _prefetch.notify_prefetch_worker()
            except Exception as error:
                print(f'prefetch worker notify failed: {error}', flush=True)
        fetch_admin_users(args.server, data['client_id'], args.cache_dir)
        addon_status = sync_client_addons(args.server, data['client_id'], args.cache_dir)
        try:
            font_status = sync_installed_fonts(args.server, args.cache_dir)
            if font_status.get('errors') or font_status.get('error'):
                print(f'font sync: {json.dumps(font_status, separators=(",", ":"))}', flush=True)
        except Exception as error:
            print(f'font sync skipped (keeping cached fonts): {error}', flush=True)
        try:
            post_addon_status(args.server, data['client_id'], addon_status)
        except Exception as error:
            print(f'addon status report failed: {error}', flush=True)
        if addon_status.get('addons') or addon_status.get('error'):
            print(f'addon sync: {json.dumps(addon_status, separators=(",", ":"))}', flush=True)
        assigned = current_layout_id
        cmd = poll_command(args.server, data['client_id'], client_auth_token())
        if cmd:
            write_pending_command(cmd, args.cache_dir)
            ack = ack_command(args.server, data['client_id'])
            print(f'heartbeat status={status} client_id={data["client_id"]} assigned_layout={assigned} command={cmd.get("action")} ack={ack}', flush=True)
        else:
            print(f'heartbeat status={status} client_id={data["client_id"]} assigned_layout={assigned}', flush=True)

        # Persist a per-display cache so the renderer can show
        # the connector / resolution label on the no-layout page.
        try:
            for d in data.get('displays') or []:
                idx = d.get('display_index')
                if idx is None: continue
                _atomic_write_text_if_changed(
                    Path(args.cache_dir, f'display-{idx}.json'),
                    __import__('json').dumps(d),
                )
        except Exception:
            pass

        # Persist a small status file so the renderer's no-layout page
        # can read live heartbeat info (last_seen, connection, assigned_layout_id)
        try:
            from datetime import datetime as _dt, timezone as _tz
            status_payload = {
                'at': _dt.now(_tz.utc).isoformat(),
                'connection': 'online' if status == 200 else 'offline',
                'assigned_layout_id': assigned,
                'pairing_code': client_pairing_code(data['client_id']),
            }
            _ensure_real_directory(Path(args.cache_dir), create=True)
            _atomic_write_text(
                Path(args.cache_dir) / 'last-heartbeat.json',
                __import__('json').dumps(status_payload),
            )
        except Exception:
            pass
        if args.once:
            print(body)
            return 0
        checkin_ok = status == 200
        if checkin_ok:
            consecutive_failures = 0
        else:
            consecutive_failures += 1
        time.sleep(next_heartbeat_sleep_seconds(
            register_response,
            args.interval,
            consecutive_failures,
            checkin_ok,
            config_payload=cfg if isinstance(cfg, dict) else None,
        ))


if __name__ == '__main__':
    raise SystemExit(main())
