#!/usr/bin/env python3
"""Screentra Cast client command actor.

Reads a pending command file written by the heartbeat agent and executes it
locally on the player device. Actions are mapped to systemctl --user calls
or cache refreshes; results are written to command-result.json for the
heartbeat to surface back to the server.
"""
from __future__ import annotations

import argparse
import datetime
import datetime as _d
import importlib.util
import json
import os
import re
import select
import selectors
import signal
import shutil
import threading
import ssl
import stat
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request
from urllib.parse import urlparse
from pathlib import Path


def _load_transcription_request_admission():
    module_path = Path(__file__).with_name(
        'screentra-stt-transcription-request-admission.py'
    )
    spec = importlib.util.spec_from_file_location(
        'screentra_stt_transcription_request_admission', module_path
    )
    if spec is None or spec.loader is None:
        raise RuntimeError('transcription request admission contract is unavailable')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _load_rollback_request_admission():
    module_path = Path(__file__).with_name(
        'screentra-client-service-rollback-request-admission.py'
    )
    spec = importlib.util.spec_from_file_location(
        'screentra_client_service_rollback_request_admission', module_path
    )
    if spec is None or spec.loader is None:
        raise RuntimeError('rollback request admission contract is unavailable')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _load_status_request_admission():
    module_path = Path(__file__).with_name(
        'screentra-client-service-status-request-admission.py'
    )
    spec = importlib.util.spec_from_file_location(
        'screentra_client_service_status_request_admission', module_path
    )
    if spec is None or spec.loader is None:
        raise RuntimeError('status request admission contract is unavailable')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_TRANSCRIPTION_REQUEST_ADMISSION = _load_transcription_request_admission()
_ROLLBACK_REQUEST_ADMISSION = _load_rollback_request_admission()
_STATUS_REQUEST_ADMISSION = _load_status_request_admission()


def _load_watchdog():
    module_path = Path(__file__).with_name('screentra-player-watchdog.py')
    if not module_path.is_file():
        return None
    spec = importlib.util.spec_from_file_location('screentra_player_watchdog', module_path)
    if spec is None or spec.loader is None:
        return None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_WATCHDOG = _load_watchdog()


def _load_diagnostics():
    module_path = Path(__file__).with_name('screentra-player-diagnostics.py')
    if not module_path.is_file():
        return None
    spec = importlib.util.spec_from_file_location('screentra_player_diagnostics', module_path)
    if spec is None or spec.loader is None:
        return None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_DIAGNOSTICS = _load_diagnostics()

MAX_PENDING_BYTES = 1 << 20
MAX_JSON_FILE_BYTES = 1 << 20
MAX_SERVER_RESPONSE_BYTES = 1 << 20
MAX_COMMAND_PAYLOAD_BYTES = 64 * 1024
MAX_BLUETOOTH_DEVICES = 128
MAX_AUDIO_SINKS = 128
MAX_CLIENT_ID_BYTES = 200
CLIENT_SERVICE_IDENTIFIER_MAX_BYTES = 128
CLIENT_SERVICE_REQUEST_ID_MAX_BYTES = 128
CLIENT_SERVICE_TRANSCRIBE_ENVELOPE_MAX_BYTES = 512
CLIENT_SERVICE_REASON_MAX_BYTES = 256

ALLOWED_CLIENT_COMMAND_ACTIONS = (
    'restart_renderer', 'restart_kiosk', 'restart_kiosk_display',
    'reload_layout', 'refresh_cache', 'pull_logs', 'clear_cache', 'update_client',
    'set_display_count', 'set_touch_binding', 'bluetooth_scan',
    'bluetooth_connect', 'audio_list', 'audio_set_default',
    'audio_set_volume', 'restart_client', 'start_display_preview',
    'stop_display_preview', 'ddc_set', 'display_settings', 'display_power', 'cec_send',
    'ir_send', 'client_service_status', 'client_service_rollback_request',
    'client_service_transcribe_request',
)
_ALLOWED_PENDING_COMMAND_FIELDS = frozenset({
    'client_id', 'action', 'payload', 'requested_at', 'requested_by', 'command_id',
    'expires_at',
})
MAX_REQUESTED_AT_BYTES = 64
MAX_REQUESTED_BY_BYTES = 128
MAX_COMMAND_ID_BYTES = 128


def _validate_client_service_identifier(value, field):
    if (not isinstance(value, str) or not value or
            len(value.encode('utf-8')) > CLIENT_SERVICE_IDENTIFIER_MAX_BYTES or
            any(not (char.isascii() and (char.isalnum() or char in '._-')) for char in value)):
        raise ValueError(f'{field} is invalid or exceeds its bound')


def validate_client_service_payload(action, payload):
    if action == 'client_service_status':
        _STATUS_REQUEST_ADMISSION.validate_status_request(payload)
        return
    if action == 'client_service_rollback_request':
        _ROLLBACK_REQUEST_ADMISSION.validate_rollback_request(payload)
        return
    if action == 'client_service_transcribe_request':
        _TRANSCRIPTION_REQUEST_ADMISSION.validate_transcription_request(payload)
        return
    if payload is None:
        return
    if not isinstance(payload, dict):
        raise ValueError('client service payload must be a JSON object')
    allowed = ({'service_id', 'activation_id', 'target_version', 'reason'}
               if action == 'client_service_rollback_request' else None)
    if allowed is None:
        return
    if set(payload) - allowed:
        raise ValueError('client service payload contains an unsupported field')
    required = {'service_id', 'activation_id'} if action == 'client_service_rollback_request' else set()
    missing = required - set(payload)
    if missing:
        raise ValueError(f'client service payload is missing {sorted(missing)[0]}')
    for field in ('service_id', 'activation_id', 'target_version'):
        if field in payload:
            _validate_client_service_identifier(payload[field], field)
    if 'reason' in payload:
        reason = payload['reason']
        if (not isinstance(reason, str) or not reason or
                len(reason.encode('utf-8')) > CLIENT_SERVICE_REASON_MAX_BYTES or
                any(ord(char) < 32 or ord(char) == 127 for char in reason)):
            raise ValueError('client service reason is invalid or exceeds its bound')


def validate_pending_command(spec, expected_client_id):
    if not isinstance(spec, dict):
        raise ValueError('pending command must be a JSON object')
    if set(spec) - _ALLOWED_PENDING_COMMAND_FIELDS:
        raise ValueError('pending command contains unsupported fields')
    if (not isinstance(expected_client_id, str) or not expected_client_id or
            len(expected_client_id.encode('utf-8')) > MAX_CLIENT_ID_BYTES):
        raise ValueError('client identity is invalid')
    if spec.get('client_id') != expected_client_id:
        raise ValueError('pending command client identity mismatch')
    if 'requested_at' in spec:
        requested_at = spec['requested_at']
        if (not isinstance(requested_at, str) or not requested_at or
                len(requested_at.encode('utf-8')) > MAX_REQUESTED_AT_BYTES or
                any(ord(char) < 32 or ord(char) == 127 for char in requested_at)):
            raise ValueError('pending command requested_at is invalid')
    if 'requested_by' in spec:
        requested_by = spec['requested_by']
        if requested_by is not None and (
                not isinstance(requested_by, str) or not requested_by or
                len(requested_by.encode('utf-8')) > MAX_REQUESTED_BY_BYTES or
                any(ord(char) < 32 or ord(char) == 127 for char in requested_by)):
            raise ValueError('pending command requested_by is invalid')
    if 'command_id' in spec:
        command_id = spec['command_id']
        if command_id is not None and (
                not isinstance(command_id, str) or not command_id or
                len(command_id.encode('utf-8')) > MAX_COMMAND_ID_BYTES or
                any(ord(char) < 32 or ord(char) == 127 for char in command_id)):
            raise ValueError('pending command command_id is invalid')
    if 'expires_at' in spec:
        expires_at = spec['expires_at']
        if expires_at is not None and (
                not isinstance(expires_at, str) or not expires_at or
                len(expires_at.encode('utf-8')) > MAX_REQUESTED_AT_BYTES or
                any(ord(char) < 32 or ord(char) == 127 for char in expires_at)):
            raise ValueError('pending command expires_at is invalid')
    action = spec.get('action')
    if action not in ALLOWED_CLIENT_COMMAND_ACTIONS:
        raise ValueError(f'unsupported client command action: {action}')
    payload = spec.get('payload')
    if payload is not None and not isinstance(payload, dict):
        raise ValueError('client command payload must be a JSON object')
    if payload is not None:
        try:
            encoded = json.dumps(
                payload,
                allow_nan=False,
                separators=(',', ':'),
            ).encode('utf-8')
        except (TypeError, ValueError, UnicodeError) as exc:
            raise ValueError('client command payload is not bounded JSON') from exc
        if len(encoded) > MAX_COMMAND_PAYLOAD_BYTES:
            raise ValueError(f'client command payload exceeds {MAX_COMMAND_PAYLOAD_BYTES} bytes')
        if 'client_id' in payload:
            raise ValueError('client identity is bound to the command envelope')
    if action == 'display_settings':
        if not isinstance(payload, dict):
            raise ValueError('display_settings payload must be a JSON object')
        allowed = {'display_index', 'brightness', 'contrast'}
        if set(payload) - allowed:
            raise ValueError('display_settings payload contains an unsupported field')
        if not isinstance(payload.get('display_index'), int) or isinstance(payload.get('display_index'), bool) or not 0 <= payload['display_index'] <= 3:
            raise ValueError('display_settings display_index must be between 0 and 3')
        supplied = [field for field in ('brightness', 'contrast') if field in payload]
        if not supplied:
            raise ValueError('display_settings requires brightness or contrast')
        for field in supplied:
            value = payload[field]
            if not isinstance(value, int) or isinstance(value, bool) or not 0 <= value <= 100:
                raise ValueError(f'display_settings {field} must be between 0 and 100')
    validate_client_service_payload(action, payload)
    return spec


def _read_bounded_response(response, maximum):
    if isinstance(maximum, bool) or not isinstance(maximum, int) or maximum < 1:
        raise ValueError('response bound is invalid')
    data = response.read(maximum + 1)
    if not isinstance(data, (bytes, bytearray)) or len(data) > maximum:
        raise ValueError('server response exceeds its bound')
    return bytes(data).decode('utf-8')


def _reject_duplicate_json_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('pending command contains duplicate JSON fields')
        result[key] = value
    return result


def _parse_pending_command(text):
    try:
        return json.loads(
            text,
            object_pairs_hook=_reject_duplicate_json_keys,
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError('non-standard JSON constant')),
        )
    except (TypeError, ValueError, UnicodeError) as exc:
        raise ValueError('pending command JSON is invalid') from exc


def _read_bounded_text(path: Path, maximum: int) -> str:
    if isinstance(maximum, bool) or not isinstance(maximum, int) or maximum < 1:
        raise ValueError('file bound is invalid')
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
    return raw.decode('utf-8')


def _read_json_file(path: Path, default):
    try:
        return json.loads(
            _read_bounded_text(path, MAX_JSON_FILE_BYTES),
            object_pairs_hook=_reject_duplicate_json_keys,
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError('non-standard JSON constant')),
        )
    except Exception:
        return default


def _server_origin(server: str) -> str:
    parsed = urllib.parse.urlsplit((server or '').strip())
    if parsed.scheme not in ('http', 'https') or not parsed.hostname or parsed.username or parsed.password or parsed.query or parsed.fragment:
        raise ValueError('configured server URL must be an HTTP(S) origin without credentials or query parameters')
    if parsed.scheme == 'http' and parsed.hostname not in {'127.0.0.1', '::1', 'localhost'} and os.environ.get('RIPLEY_ALLOW_INSECURE_HTTP', '').lower() not in ('1', 'true', 'yes'):
        raise ValueError('non-loopback HTTP server URLs require explicit RIPLEY_ALLOW_INSECURE_HTTP=1')
    return urllib.parse.urlunsplit((parsed.scheme, parsed.netloc, parsed.path.rstrip('/'), '', ''))


def _shared_current_server_url(fallback: str | None = None) -> str:
    """Prefer the shared current-server file so failover is visible without restart."""
    path = Path.home() / '.local/share/screentra-client/server'
    try:
        value = _read_bounded_text(path, 4096).strip()
        if value:
            return _server_origin(value)
    except Exception:
        pass
    if fallback:
        return _server_origin(fallback)
    raise ValueError('configured server URL must be an HTTP(S) origin without credentials or query parameters')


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


def _atomic_write_text(path: Path, text: str, mode: int = 0o600) -> None:
    """Replace a cache JSON file atomically without following symlinks."""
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


MAX_SUBPROCESS_OUTPUT_BYTES = 64 * 1024
MAX_HARDWARE_MESSAGE_BYTES = 512


def _bound_subprocess_output(value: str) -> str:
    encoded = value.encode('utf-8', errors='replace')
    if len(encoded) <= MAX_SUBPROCESS_OUTPUT_BYTES:
        return value
    return encoded[:MAX_SUBPROCESS_OUTPUT_BYTES].decode('utf-8', errors='ignore')


def _bound_hardware_message(value: str) -> str:
    encoded = str(value).encode('utf-8', errors='replace')
    if len(encoded) <= MAX_HARDWARE_MESSAGE_BYTES:
        return str(value)
    return encoded[:MAX_HARDWARE_MESSAGE_BYTES].decode('utf-8', errors='ignore')


def _run_list(args: list[str], timeout: int = 20, input_data: str | None = None, env: dict[str, str] | None = None) -> tuple[int, str, str]:
    process = None
    selector = None
    try:
        process = subprocess.Popen(
            args,
            stdin=subprocess.PIPE if input_data is not None else subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=False,
            env=env,
        )
        if process.stdin is not None:
            process.stdin.write((input_data or '').encode('utf-8'))
            process.stdin.close()
        assert process.stdout is not None and process.stderr is not None
        selector = selectors.DefaultSelector()
        selector.register(process.stdout, selectors.EVENT_READ, 'stdout')
        selector.register(process.stderr, selectors.EVENT_READ, 'stderr')
        buffers = {'stdout': bytearray(), 'stderr': bytearray()}
        deadline = time.monotonic() + timeout
        while selector.get_map():
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise subprocess.TimeoutExpired(args, timeout)
            for key, _ in selector.select(remaining):
                chunk = os.read(key.fileobj.fileno(), MAX_SUBPROCESS_OUTPUT_BYTES + 1)
                if not chunk:
                    selector.unregister(key.fileobj)
                    key.fileobj.close()
                    continue
                buffer = buffers[key.data]
                buffer.extend(chunk)
                if len(buffer) > MAX_SUBPROCESS_OUTPUT_BYTES:
                    raise ValueError('subprocess output exceeds its bound')
        returncode = process.wait(timeout=max(deadline - time.monotonic(), 0.001))
        return (
            returncode,
            bytes(buffers['stdout']).decode('utf-8', errors='replace').strip(),
            bytes(buffers['stderr']).decode('utf-8', errors='replace').strip(),
        )
    except Exception as e:
        if process is not None and process.poll() is None:
            process.kill()
        if process is not None:
            try:
                process.wait(timeout=1)
            except Exception:
                pass
            for stream in (process.stdin, process.stdout, process.stderr):
                if stream is not None:
                    try:
                        stream.close()
                    except Exception:
                        pass
        if selector is not None:
            selector.close()
        return 1, '', _bound_hardware_message(str(e))
    finally:
        if selector is not None:
            selector.close()


def _restart_kiosk(index=0):
    """0.1.13: kiosk restart via the root path unit's request file (NoNewPrivileges-safe), else sudo."""
    try:
        index = int(index)
    except (TypeError, ValueError):
        return 1, '', 'bad display index'
    if not 0 <= index <= 7:
        return 1, '', 'display index out of range'
    control = Path('/run/screentra-cast/control')
    try:
        if control.is_dir() and not control.is_symlink():
            (control / f'restart-kiosk@{index}').write_text('1')
            return 0, 'restart requested', ''
    except OSError:
        pass
    return _run_list(['sudo', '-n', 'systemctl', 'restart', f'screentra-cast-kiosk@{index}.service'])


def ddcutil_detect(bus: str | None = None) -> tuple[bool, str]:
    """Run ddcutil detect to refresh display cache. Returns (ok, message)."""
    bus = _validate_ddc_bus(bus)
    args = ['sudo', '-n', 'ddcutil', 'detect']
    if bus:
        args.extend(['--bus', bus])
    rc, out, err = _run_list(args)
    if rc == 0:
        return True, _bound_hardware_message(out.strip())
    return False, _bound_hardware_message(err.strip() or out.strip())


_DDC_VCP_RE = re.compile(r'^[0-9A-Fa-f]{1,2}$')
_DDC_BUS_RE = re.compile(r'^[1-9][0-9]{0,2}$')


def _validate_ddc_vcp(value: str) -> str:
    if not isinstance(value, str) or _DDC_VCP_RE.fullmatch(value) is None:
        raise ValueError('DDC VCP code is not allowlisted')
    return value


def _validate_ddc_value(value: int) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or not 0 <= value <= 65535:
        raise ValueError('DDC value is outside its bound')
    return value


def _validate_ddc_bus(value: str | None) -> str | None:
    if value is None:
        return None
    if not isinstance(value, str) or _DDC_BUS_RE.fullmatch(value) is None or int(value) > 255:
        raise ValueError('DDC bus is not allowlisted')
    return value


def apply_ddc_control(vcp_code: str, value: int, bus: str | None = None, has_layout: bool = False) -> tuple[bool, str]:
    """Set a bounded DDC/CI VCP value via ddcutil."""
    vcp_code = _validate_ddc_vcp(vcp_code)
    value = _validate_ddc_value(value)
    bus = _validate_ddc_bus(bus)
    if not isinstance(has_layout, bool):
        raise ValueError('DDC layout flag is invalid')
    args = ['sudo', '-n', 'ddcutil', 'setvcp']
    if bus:
        args.extend(['--bus', bus])
    args.extend([vcp_code, str(value)])

    def _do_set():
        rc, out, err = _run_list(args)
        if rc == 0:
            return True, f'DDC: {vcp_code}={value}' + (f' ({_bound_hardware_message(out.strip())})' if out.strip() else '')
        err_msg = err.strip() or out.strip()
        if 'not found' in err_msg.lower() or 'no such file' in err_msg.lower():
            return False, f'ddcutil_not_installed: {_bound_hardware_message(err_msg)}'
        if 'unable to open' in err_msg.lower() or 'i2c' in err_msg.lower() or 'no bus' in err_msg.lower():
            return False, 'ddcutil_no_bus', err_msg
        if 'communication' in err_msg.lower() or 'timeout' in err_msg.lower():
            return False, f'ddcutil_no_support: {_bound_hardware_message(err_msg)}'
        return False, f'DDC failed (rc={rc}): {_bound_hardware_message(err_msg)}'

    ok, msg_or_tag, *extra = _do_set()
    if ok:
        return True, msg_or_tag

    # Retry once if has_layout and display was not found
    if has_layout and msg_or_tag == 'ddcutil_no_bus':
        err_msg = extra[0] if extra else ''
        ddcutil_detect(bus)
        ok2, msg2 = _do_set()
        if ok2:
            return True, f'{msg2} (re-detected)'
        return False, f'{msg_or_tag}: {_bound_hardware_message(err_msg)} — retry after re-detection failed: {_bound_hardware_message(msg2)}'

    return False, msg_or_tag


_CEC_COMMAND_RE = re.compile(r'^(?:pow|standby|is) [0-9A-Fa-f]$')


def _validate_cec_command(cec_cmd: str) -> str:
    if not isinstance(cec_cmd, str) or len(cec_cmd.encode('utf-8')) > 32 or _CEC_COMMAND_RE.fullmatch(cec_cmd) is None:
        raise ValueError('CEC command is not allowlisted')
    return cec_cmd


def apply_cec_command(cec_cmd: str) -> tuple[bool, str]:
    """Send a bounded allowlisted CEC command via cec-client."""
    cec_cmd = _validate_cec_command(cec_cmd)
    rc, out, err = _run_list(
        ['sudo', '-n', 'cec-client', '-d', '1', '-s'],
        input_data=f'{cec_cmd}\n',
    )
    if rc == 0:
        return True, f'CEC: {cec_cmd}' + (f' — {_bound_hardware_message(out.strip())}' if out.strip() else '')
    return False, f'CEC failed (rc={rc}): {_bound_hardware_message(err.strip() or out.strip())}'


def _bluetoothctl_devices(text: str) -> list[dict]:
    devices = []
    seen = set()
    for line in (text or '').splitlines():
        match = re.match(r'^\s*Device\s+([0-9A-Fa-f:]{17})\s*(.*)$', line)
        if not match:
            continue
        address = match.group(1).upper()
        if address in seen:
            continue
        seen.add(address)
        try:
            name = _validate_bluetooth_name(match.group(2).strip())
        except ValueError:
            name = address
        devices.append({'address': address, 'name': name or address})
        if len(devices) >= MAX_BLUETOOTH_DEVICES:
            break
    return devices


def _validate_bluetooth_name(value: str) -> str:
    if not isinstance(value, str) or not value or len(value.encode('utf-8')) > 128 or any(ord(char) < 32 or ord(char) == 127 for char in value):
        raise ValueError('Bluetooth device name is invalid')
    return value.strip()


def _bounded_integer_input(value, minimum: int, maximum: int, label: str) -> int:
    if isinstance(value, bool):
        raise ValueError(f'{label} must be an integer')
    if isinstance(value, int):
        parsed = value
    elif isinstance(value, str) and re.fullmatch(r'[0-9]+', value):
        parsed = int(value)
    else:
        raise ValueError(f'{label} must be an integer')
    return max(minimum, min(parsed, maximum))


def _validate_display_index(value) -> int:
    if isinstance(value, bool):
        raise ValueError('display index is invalid')
    if isinstance(value, int):
        index = value
    elif isinstance(value, str) and re.fullmatch(r'[0-9]+', value):
        index = int(value)
    else:
        raise ValueError('display index is invalid')
    if not 0 <= index <= 3:
        raise ValueError('display index is outside the supported range')
    return index


def _validate_optional_bool(value, label: str) -> bool:
    if not isinstance(value, bool):
        raise ValueError(f'{label} must be boolean')
    return value


def bluetooth_scan(payload: dict | None) -> tuple[bool, str, dict]:
    payload = payload or {}
    if not isinstance(payload, dict):
        return False, 'Bluetooth scan payload must be an object', {}
    try:
        duration = _bounded_integer_input(payload.get('duration_seconds', 10), 5, 30, 'duration')
    except ValueError:
        return False, 'Bluetooth scan duration must be a number from 5 to 30 seconds', {}
    if shutil.which('bluetoothctl') is None:
        return False, 'bluetoothctl is not installed on this client', {'devices': []}
    _run_list(['bluetoothctl', 'power', 'on'], timeout=10)
    rc, out, err = _run_list(['bluetoothctl', '--timeout', str(duration), 'scan', 'on'], timeout=duration + 10)
    _, listed, list_err = _run_list(['bluetoothctl', 'devices'], timeout=10)
    devices = _bluetoothctl_devices(listed or out)
    if not devices and rc != 0:
        return False, f'Bluetooth scan failed: {_bound_hardware_message(err or out or list_err or "unknown error")}', {'devices': []}
    return True, f'Bluetooth scan found {len(devices)} device(s)', {'devices': devices, 'duration_seconds': duration}


def _find_bluetooth_sink(address: str, name: str | None) -> str | None:
    if shutil.which('wpctl') is None:
        return None
    _, output, _ = _run_list(['wpctl', 'status'], timeout=10)
    address_key = re.sub(r'[^0-9a-f]', '', address.lower())
    name_key = (name or '').strip().lower()
    for line in (output or '').splitlines():
        if not re.search(r'bluez_(?:output|sink)', line, re.IGNORECASE):
            continue
        normalized = re.sub(r'[^0-9a-f]', '', line.lower())
        if address_key and address_key not in normalized and name_key not in line.lower():
            continue
        match = re.match(r'^\s*[│*]*\s*(\d+)\.\s+', line)
        if match:
            return match.group(1)
    return None


def bluetooth_connect(payload: dict | None) -> tuple[bool, str, dict]:
    payload = payload or {}
    if not isinstance(payload, dict):
        return False, 'Bluetooth connect payload must be an object', {}
    raw_address = payload.get('address')
    raw_name = payload.get('name')
    if not isinstance(raw_address, str) or (raw_name is not None and not isinstance(raw_name, str)):
        return False, 'Bluetooth address and name must be strings', {}
    address = raw_address.strip().upper()
    raw_name = raw_name.strip() if raw_name is not None else ''
    try:
        name = _validate_bluetooth_name(raw_name) if raw_name else address
    except ValueError:
        return False, 'Bluetooth device name is invalid', {}
    if not re.fullmatch(r'[0-9A-F]{2}(?::[0-9A-F]{2}){5}', address):
        return False, 'A valid Bluetooth device address is required', {}
    if shutil.which('bluetoothctl') is None:
        return False, 'bluetoothctl is not installed on this client', {}
    _run_list(['bluetoothctl', 'power', 'on'], timeout=10)
    rc, out, err = _run_list(['bluetoothctl', 'connect', address], timeout=30)
    text = '\n'.join(v for v in (out, err) if v)
    message_text = _bound_hardware_message(text)
    connected = rc == 0 and not re.search(r'failed|not available|error', text, re.IGNORECASE)
    details = {'address': address, 'name': name, 'connected': connected, 'bluetooth_output': _bound_hardware_message(text[-1200:])}
    if not connected:
        return False, f'Bluetooth connection failed: {message_text or f"exit code {rc}"}', details
    time.sleep(1)
    sink_id = _find_bluetooth_sink(address, name)
    if sink_id and shutil.which('wpctl'):
        sink_rc, sink_out, sink_err = _run_list(['wpctl', 'set-default', sink_id], timeout=10)
        details['audio_sink_id'] = sink_id
        details['audio_device_selected'] = sink_rc == 0
        if sink_rc == 0:
            return True, f'Connected to {name}; Bluetooth audio output selected', details
        details['audio_selection_error'] = _bound_hardware_message(sink_err or sink_out)
    else:
        details['audio_device_selected'] = False
        details['audio_selection_error'] = 'Bluetooth connected, but no PipeWire Bluetooth audio sink was found yet'
    return True, f'Connected to {name}; audio output selection may require a short PipeWire delay', details


def _wpctl_sinks(text: str) -> list[dict]:
    sinks = []
    in_sinks = False
    for line in (text or '').splitlines():
        stripped = line.strip()
        if re.search(r'\b(?:Audio )?Sinks:', stripped, re.IGNORECASE):
            in_sinks = True
            continue
        if in_sinks and re.search(r'\b(?:Devices|Sources|Filters|Streams|Audio Sources):', stripped, re.IGNORECASE):
            break
        if not in_sinks:
            continue
        match = re.search(r'(?<!\d)(\d+)\.\s+(.+?)\s*$', line)
        if not match:
            continue
        sink_id = match.group(1)
        if len(sink_id) > 8:
            continue
        name = re.sub(r'^\*\s*', '', match.group(2)).strip()
        name = re.sub(r'\s+\[vol:.*?\]\s*$', '', name).strip()
        name = _validate_audio_device_name(name)
        if not any(item['id'] == sink_id for item in sinks):
            sinks.append({'id': sink_id, 'name': name, 'default': '*' in line[:match.start(2)]})
            if len(sinks) >= MAX_AUDIO_SINKS:
                break
    return sinks


def _validate_audio_device_name(value: str) -> str:
    if not isinstance(value, str) or len(value.encode('utf-8')) > 128 or any(ord(char) < 32 or ord(char) == 127 for char in value):
        return 'unnamed audio device'
    return value.strip() or 'unnamed audio device'


def audio_list() -> tuple[bool, str, dict]:
    if shutil.which('wpctl') is None:
        return False, 'wpctl is not installed on this client', {'devices': []}
    rc, out, err = _run_list(['wpctl', 'status'], timeout=10)
    devices = _wpctl_sinks(out)
    if rc != 0:
        return False, f'Audio device scan failed: {_bound_hardware_message(err or out or f"exit code {rc}")}', {'devices': devices}
    return True, f'Found {len(devices)} audio output device(s)', {'devices': devices}


def _validate_audio_sink_id(value: str) -> str:
    if not isinstance(value, str) or value == '@DEFAULT_AUDIO_SINK@':
        if value == '@DEFAULT_AUDIO_SINK@':
            return value
        raise ValueError('audio sink identifier is invalid')
    if not re.fullmatch(r'[0-9]{1,8}', value):
        raise ValueError('audio sink identifier is invalid')
    return value


def audio_set_default(payload: dict | None) -> tuple[bool, str, dict]:
    payload = payload or {}
    if not isinstance(payload, dict):
        return False, 'Audio payload must be an object', {}
    raw_sink_id = payload.get('sink_id')
    if not isinstance(raw_sink_id, str):
        return False, 'A valid audio output device is required', {}
    try:
        sink_id = _validate_audio_sink_id(raw_sink_id.strip())
    except ValueError:
        return False, 'A valid audio output device is required', {}
    if shutil.which('wpctl') is None:
        return False, 'wpctl is not installed on this client', {}
    rc, out, err = _run_list(['wpctl', 'set-default', sink_id], timeout=10)
    if rc == 0:
        return True, f'Audio output selected: {sink_id}', {'sink_id': sink_id}
    return False, f'Audio output selection failed: {_bound_hardware_message(err or out or f"exit code {rc}")}', {'sink_id': sink_id}


def audio_set_volume(payload: dict | None) -> tuple[bool, str, dict]:
    payload = payload or {}
    if not isinstance(payload, dict):
        return False, 'Audio payload must be an object', {}
    raw_sink_id = payload.get('sink_id', '@DEFAULT_AUDIO_SINK@')
    raw_value = payload.get('value')
    if not isinstance(raw_sink_id, str):
        return False, 'Volume must be a number from 0 to 100', {}
    try:
        sink_id = _validate_audio_sink_id(raw_sink_id.strip())
        value = _bounded_integer_input(raw_value, 0, 100, 'volume')
    except (TypeError, ValueError):
        return False, 'Volume must be a number from 0 to 100', {}
    if not sink_id.isdigit() and sink_id != '@DEFAULT_AUDIO_SINK@':
        return False, 'A valid audio output device is required', {}
    if shutil.which('wpctl') is None:
        return False, 'wpctl is not installed on this client', {}
    rc, out, err = _run_list(['wpctl', 'set-volume', sink_id, f'{value}%'], timeout=10)
    if rc == 0:
        return True, f'Client audio volume set to {value}%', {'sink_id': sink_id, 'volume': value}
    return False, f'Client audio volume failed: {_bound_hardware_message(err or out or f"exit code {rc}")}', {'sink_id': sink_id, 'volume': value}


def restart_client() -> tuple[bool, str, dict]:
    if shutil.which('systemctl') is None:
        return False, 'systemctl is not available on this client', {}
    rc, out, err = _run_list(['sudo', '-n', 'systemctl', 'reboot'], timeout=20)
    if rc == 0:
        return True, 'Client reboot requested', {'reboot_requested': True}
    return False, f'Client reboot failed: {_bound_hardware_message(err or out or f"exit code {rc}")}', {'reboot_requested': False}


def has_systemctl_user() -> bool:
    if shutil.which("systemctl") is None:
        return False
    rc, _, _ = _run_list(["systemctl", "--user", "status"])
    return rc == 0


def systemctl_user(action: str, unit: str) -> tuple[bool, str]:
    rc, out, err = _run_list(["systemctl", "--user", action, unit])
    ok = rc == 0
    return ok, _bound_hardware_message((out or err or f"{action} {unit} rc={rc}").strip())


def restart_system_kiosk() -> tuple[bool, str]:
    """Restart the system kiosk wrapper used by the deployed player.

    Some installations run the renderer and Chromium as children of the
    system-level kiosk service rather than under a persistent systemd --user
    manager. In that layout there is no user D-Bus session for the actor, so
    the user-unit path cannot work. Restarting the kiosk wrapper is the
    supported fallback and brings the renderer/browser pair back together.
    """
    rc, out, err = _restart_kiosk(0)
    return rc == 0, _bound_hardware_message((out or err or f'restart screentra-cast-kiosk@0.service rc={rc}').strip())


def apply_display_count(cache_dir: Path, max_displays) -> tuple[bool, str, dict]:
    """Persist active display count and apply renderer/browser services.

    One labwc compositor owns DRM (system screentra-cast-kiosk@0). Secondary
    displays are Chromium windows attached to wayland-0 via user
    screentra-kiosk-browser@N services; never start extra system labwc seats on a
    single-GPU player.
    """
    install_dir = cache_dir.parent
    config_path = install_dir / 'config.json'
    try:
        cfg = _read_json_file(config_path, {})
    except Exception:
        cfg = {}
    if not isinstance(cfg, dict):
        cfg = {}
    try:
        raw_installer = cfg.get('installer_detected_max_displays', 1)
        installer = _bounded_integer_input(raw_installer, 1, 4, 'display count')
    except ValueError:
        installer = 1
    if max_displays is None:
        override = None
        active = installer
    else:
        try:
            override = _bounded_integer_input(max_displays, 1, min(installer, 4), 'display count')
        except ValueError:
            return False, 'display count must be numeric', {}
        active = override
    cfg['installer_detected_max_displays'] = installer
    cfg['max_displays'] = override
    cfg.setdefault('last_detected_displays', [])
    _ensure_real_directory(config_path.parent, create=True)
    _atomic_write_text(config_path, json.dumps(cfg, indent=2))

    details = {'config_path': str(config_path), 'installer_detected_max_displays': installer, 'max_displays': override, 'active_max_displays': active, 'steps': []}
    if has_systemctl_user():
        _run_list(['systemctl', '--user', 'daemon-reload'])
        for i in range(4):
            if i < active:
                ok1, msg1 = systemctl_user('enable', f'screentra-client-renderer@{i}.service')
                ok2, msg2 = systemctl_user('restart', f'screentra-client-renderer@{i}.service')
                details['steps'].append({'unit': f'screentra-client-renderer@{i}.service', 'enable': ok1, 'restart': ok2, 'message': msg2 or msg1})
                if i > 0:
                    ok3, msg3 = systemctl_user('enable', f'screentra-kiosk-browser@{i}.service')
                    ok4, msg4 = systemctl_user('restart', f'screentra-kiosk-browser@{i}.service')
                    details['steps'].append({'unit': f'screentra-kiosk-browser@{i}.service', 'enable': ok3, 'restart': ok4, 'message': msg4 or msg3})
            else:
                ok1, msg1 = systemctl_user('stop', f'screentra-client-renderer@{i}.service')
                ok2, msg2 = systemctl_user('disable', f'screentra-client-renderer@{i}.service')
                ok3, msg3 = systemctl_user('stop', f'screentra-kiosk-browser@{i}.service')
                ok4, msg4 = systemctl_user('disable', f'screentra-kiosk-browser@{i}.service')
                details['steps'].append({'unit': f'display-{i}', 'disabled': True, 'messages': [msg1,msg2,msg3,msg4]})
    # Prevent accidental second DRM-master labwc seats; display 1+ attach to wayland-0.
    for i in range(1,4):
        _run_list(['sudo', '-n', 'systemctl', 'disable', '--now', f'screentra-cast-kiosk@{i}.service'])
        details['steps'].append({'unit': f'screentra-cast-kiosk@{i}.service', 'disabled_system_seat': True})

    # Apply compositor output policy live when wayland-0 is available. Do not
    # restart labwc just to change display count; restarting can briefly drop DRM
    # and leave stale Chromium/orphan labwc processes. Boot-time policy remains in
    # screentra-kiosk.sh for reboots.
    try:
        env = os.environ.copy()
        env.setdefault('XDG_RUNTIME_DIR', f'/run/user/{os.getuid()}')
        env.setdefault('WAYLAND_DISPLAY', 'wayland-0')
        out = _bounded_check_output(['wlr-randr', '--json'], MAX_WLR_JSON_BYTES, 3, env=env)
        data = json.loads(
            out,
            parse_constant=lambda _: (_ for _ in ()).throw(ValueError('non-standard JSON constant')),
        )
        if not isinstance(data, list):
            raise ValueError('wlr-randr output is not a list')
        outputs = [o for o in data[:MAX_WLR_OUTPUTS] if isinstance(o, dict) and o.get('name')]
        outputs.sort(key=lambda o: o.get('name',''))
        x = 0
        for idx, o in enumerate(outputs):
            name = o.get('name')
            try:
                name = _validate_display_connector(name)
            except ValueError:
                continue
            cur = next((m for m in o.get('modes', []) if m.get('current')), None)
            pref = next((m for m in o.get('modes', []) if m.get('preferred')), None)
            mode = cur or pref or {}
            width = int(mode.get('width') or 0)
            if idx < active:
                rc, _, err = _run_list(
                    ['wlr-randr', '--output', name, '--on', '--pos', f'{x},0'],
                    timeout=5,
                    env=env,
                )
                details['steps'].append({'output': name, 'action': 'on', 'x': x, 'code': rc, 'stderr': _bound_hardware_message(err)})
                x += width
            elif o.get('enabled'):
                rc, _, err = _run_list(
                    ['wlr-randr', '--output', name, '--off'],
                    timeout=5,
                    env=env,
                )
                details['steps'].append({'output': name, 'action': 'off', 'code': rc, 'stderr': _bound_hardware_message(err)})
    except Exception as e:
        details['steps'].append({'output_policy': 'skipped', 'error': _bound_hardware_message(str(e))})
        rc,out,err = _restart_kiosk(0)
        details['steps'].append({'unit': 'screentra-cast-kiosk@0.service', 'restart_code': rc, 'message': _bound_hardware_message(out or err)})

    ok = has_systemctl_user()
    return ok, f'active display count set to {active}', details


_TOUCH_DEVICE_RE = re.compile(r'^/dev/[A-Za-z0-9._:+@/-]{1,240}$')


def _validate_touch_device_path(value: str | None) -> str | None:
    if value is None or value == '':
        return None
    if not isinstance(value, str) or '..' in value or _TOUCH_DEVICE_RE.fullmatch(value) is None:
        raise ValueError('touch device path is not allowlisted')
    return value


def _validate_touch_device_name(value: str | None) -> str | None:
    if value is None or value == '':
        return None
    if not isinstance(value, str) or len(value.encode('utf-8')) > 128 or any(ord(char) < 32 or ord(char) == 127 for char in value):
        raise ValueError('touch device name is not bounded')
    return value.strip() or None


def _validate_actor_label(value: str | None, field: str) -> str | None:
    if value is None or value == '':
        return None
    if not isinstance(value, str) or len(value.encode('utf-8')) > 128 or any(ord(char) < 32 or ord(char) == 127 for char in value):
        raise ValueError(f'{field} is not bounded')
    return value.strip() or None


def _resolve_touch_name(device_path: str | None, device_name: str | None = None) -> str | None:
    if device_name:
        return _validate_touch_device_name(device_name)
    if not device_path:
        return None
    try:
        blocks = _read_bounded_text(Path('/proc/bus/input/devices'), 256 * 1024).split('\n\n')
        target = Path(device_path).name
        for block in blocks:
            if target not in block:
                continue
            for line in block.splitlines():
                if line.startswith('N:') and 'Name=' in line:
                    return _validate_touch_device_name(line.split('Name=', 1)[1].strip().strip('"'))
    except Exception:
        pass
    return None


_DISPLAY_CONNECTOR_RE = re.compile(r'^[A-Za-z0-9_.:-]{1,128}$')


def _validate_display_connector(value: str) -> str:
    if not isinstance(value, str) or len(value.encode('utf-8')) > 128 or _DISPLAY_CONNECTOR_RE.fullmatch(value) is None:
        raise ValueError('display connector is not allowlisted')
    return value


def _display_connectors_for_indexes(config: dict, indexes: list[int]) -> list[str]:
    displays = config.get('last_detected_displays') or []
    out = []
    for idx in indexes:
        for d in displays:
            try:
                if int(d.get('display_index', -1)) == int(idx):
                    c = d.get('connector') or d.get('label')
                    try:
                        c = _validate_display_connector(c)
                    except ValueError:
                        continue
                    if c not in out:
                        out.append(c)
                    break
            except Exception:
                continue
    return out


def apply_touch_binding(cache_dir: Path, payload: dict) -> tuple[bool, str, dict]:
    install_dir = cache_dir.parent
    config_path = install_dir / 'config.json'
    try:
        cfg = _read_json_file(config_path, {})
    except Exception:
        cfg = {}
    if not isinstance(cfg, dict):
        cfg = {}
    dev_path = _validate_touch_device_path(payload.get('device_path') or payload.get('path'))
    dev_name = _resolve_touch_name(dev_path, payload.get('device_name'))
    requested_by = _validate_actor_label(payload.get('requested_by'), 'touch binding requester')
    allow_joined = payload.get('allow_joined_displays', False)
    if not isinstance(allow_joined, bool):
        raise ValueError('joined display flag is invalid')
    raw_indexes = payload.get('target_display_indexes') or payload.get('display_indexes') or payload.get('display_index') or [0]
    if not isinstance(raw_indexes, list):
        raw_indexes = [raw_indexes]
    indexes = []
    for v in raw_indexes:
        try:
            if isinstance(v, bool):
                raise ValueError
            i = max(0, min(int(v), 3))
            if i not in indexes:
                indexes.append(i)
        except Exception:
            pass
    if not indexes:
        indexes = [0]
    indexes = indexes[:2] if allow_joined else indexes[:1]
    binding = {
        'device_path': dev_path,
        'device_name': dev_name,
        'target_display_indexes': indexes,
        'target_connectors': _display_connectors_for_indexes(cfg, indexes),
        'allow_joined_displays': allow_joined,
        'updated_at': datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None).isoformat() + 'Z',
        'updated_by': requested_by or 'actor',
    }
    cfg['touch_binding'] = binding
    _ensure_real_directory(config_path.parent, create=True)
    _atomic_write_text(config_path, json.dumps(cfg, indent=2))
    if dev_path:
        _ensure_real_directory(cache_dir, create=True)
        _atomic_write_text(Path(cache_dir, 'touch-device.json'), json.dumps({'path': dev_path, 'name': dev_name}, indent=2))
    details = {'config_path': str(config_path), 'touch_binding': binding, 'steps': []}
    # Restart labwc so rc.xml <touch> mapping is reloaded, then let browser services return.
    rc, out, err = _restart_kiosk(0)
    details['steps'].append({'unit': 'screentra-cast-kiosk@0.service', 'restart_code': rc, 'message': _bound_hardware_message(out or err)})
    if has_systemctl_user():
        systemctl_user('restart', 'screentra-client-heartbeat.service')
        for i in range(4):
            systemctl_user('try-restart', f'screentra-client-renderer@{i}.service')
            systemctl_user('try-restart', f'screentra-kiosk-browser@{i}.service')
    ok = rc == 0 or has_systemctl_user()
    return ok, 'touch binding applied; labwc/browser services restarted', details


def tls_context(cache_dir: Path | None = None):
    """Use the Screentra Cast CA bundle directly when present, independent of OS trust."""
    candidates = []
    if os.environ.get('RIPLEY_CA_CERT'):
        candidates.append(Path(os.environ['RIPLEY_CA_CERT']))
    if cache_dir is not None:
        candidates.append(cache_dir.parent / 'screentra-cast-signage-ca.crt')
    candidates.append(Path.home() / '.local/share/ripley-player-client/screentra-cast-signage-ca.crt')
    for cafile in candidates:
        if cafile.exists():
            try:
                ca_data = _read_bounded_text(cafile, 256 * 1024)
                return ssl.create_default_context(cadata=ca_data)
            except Exception as e:
                print(f'warning: failed to load Screentra Cast CA {cafile}: {e}', flush=True)
    raise RuntimeError('Screentra Cast CA certificate is unavailable or invalid')


def validate_server_url(server: str):
    parsed = urlparse((server or '').strip())
    if parsed.scheme not in ('https', 'http') or not parsed.hostname:
        raise ValueError('server URL must include an https:// origin')
    if parsed.scheme == 'http' and parsed.hostname not in ('127.0.0.1', 'localhost', '::1'):
        raise ValueError('non-loopback server URLs must use HTTPS')
    return parsed

def urlopen_ripley(req, timeout=10, cache_dir: Path | None = None):
    kw = {'timeout': timeout}
    parsed = validate_server_url(req.full_url)
    if parsed.scheme == 'https':
        ctx = tls_context(cache_dir)
        kw['context'] = ctx
    return urllib.request.urlopen(req, **kw)


def _preview_pid_path(cache_dir: Path, display_index: int) -> Path:
    return cache_dir / f'display-preview-{display_index}.pid'


def _preview_state_path(cache_dir: Path, display_index: int) -> Path:
    return cache_dir / f'display-preview-{display_index}.json'


def _preview_token(cache_dir: Path) -> str:
    token_path = cache_dir.parent / 'client-auth-token'
    try:
        token = _read_bounded_text(token_path, 4096).strip()
    except Exception:
        return ''
    return token


def _write_preview_state(cache_dir: Path, display_index: int, state: dict) -> None:
    _atomic_write_text(_preview_state_path(cache_dir, display_index), json.dumps(state, indent=2))


def _preview_connector(cache_dir: Path, display_index: int) -> str | None:
    data = _read_json_file(cache_dir / f'display-{display_index}.json', {})
    connector = data.get('connector')
    try:
        return _validate_display_connector(connector) if connector else None
    except ValueError:
        return None


def _discover_sway_socket(runtime: str, env: dict[str, str]) -> str | None:
    """Return a live Sway IPC socket, ignoring stale sockets in the runtime dir."""
    if not shutil.which('swaymsg'):
        return None
    candidates = []
    configured = env.get('SWAYSOCK')
    if configured:
        candidates.append(Path(configured))
    try:
        discovered = sorted(
            (p for p in Path(runtime).glob('sway-ipc.*.sock') if p.is_socket()),
            key=lambda p: p.stat().st_mtime_ns,
            reverse=True,
        )
    except OSError:
        discovered = []
    candidates.extend(path for path in discovered if path not in candidates)
    for socket_path in candidates[:8]:
        rc, _, _ = _run_list(
            ['swaymsg', '-s', str(socket_path), '-t', 'get_version'],
            timeout=3,
            env=env,
        )
        if rc == 0:
            return str(socket_path)
    return None


def _preview_wayland_env() -> dict[str, str]:
    """Provide Wayland runtime variables when the actor is a system service."""
    env = os.environ.copy()
    runtime = env.get('XDG_RUNTIME_DIR')
    if not runtime:
        for candidate in ('/run/board', f"/run/user/{os.getuid()}"):
            if Path(candidate).is_dir():
                runtime = candidate
                env['XDG_RUNTIME_DIR'] = candidate
                break
    if runtime and not env.get('WAYLAND_DISPLAY'):
        sockets = sorted(
            p for p in Path(runtime).glob('wayland-*')
            if p.is_socket()
        )
        if sockets:
            env['WAYLAND_DISPLAY'] = sockets[0].name
    if runtime and not env.get('SWAYSOCK'):
        sway_socket = _discover_sway_socket(runtime, env)
        if sway_socket:
            env['SWAYSOCK'] = sway_socket
    return env


def _display_renderer_units(display_index: int) -> list[tuple[str, str]]:
    if display_index == 0:
        return [('system', 'screentra-cast-kiosk@0.service')]
    return [
        ('user', f'screentra-client-renderer@{display_index}.service'),
        ('user', f'screentra-kiosk-browser@{display_index}.service'),
    ]


def display_renderer_active(display_index: int) -> bool:
    """Return whether the display-specific renderer/browser is active."""
    units = _display_renderer_units(display_index)
    for scope, unit_name in units:
        if scope == 'system':
            rc, _, _ = _run_list(
                ['sudo', '-n', 'systemctl', 'is-active', '--quiet', unit_name],
                timeout=10,
            )
            if rc != 0:
                return False
        elif not systemctl_user('is-active', unit_name)[0]:
            return False
    return True


def _system_display_renderer_action(action: str, unit_name: str) -> tuple[bool, str]:
    rc, out, err = _run_list(
        ['sudo', '-n', 'systemctl', action, unit_name],
        timeout=30,
    )
    return rc == 0, _bound_hardware_message((out or err or f'{action} {unit_name} rc={rc}').strip())


def stop_display_renderer(display_index: int) -> tuple[bool, str]:
    """Stop rendering for one display while leaving the control plane alive."""
    units = list(reversed(_display_renderer_units(display_index)))
    messages = []
    for scope, unit_name in units:
        if scope == 'system':
            ok, message = _system_display_renderer_action('stop', unit_name)
        else:
            ok, message = systemctl_user('stop', unit_name)
        messages.append(message)
        if not ok:
            return False, _bound_hardware_message('; '.join(messages))
    return True, _bound_hardware_message('; '.join(messages))


def suspend_primary_display_renderer(env: dict[str, str]) -> tuple[bool, str]:
    """Stop display 0's browser/renderer without stopping its compositor.

    The primary system kiosk unit owns Sway as well as the browser and
    renderer. Stopping that unit destroys the compositor and therefore loses
    the DPMS state. Close only the display-0 Chromium surface and terminate
    only the display-0 renderer process; leave the unit/Sway alive so the
    compositor can keep the output powered off and receive the later wake
    command.
    """
    socket = env.get('SWAYSOCK')
    if not socket:
        return False, 'active Sway compositor socket is unavailable'
    messages = []
    rc, out, err = _run_list(
        [
            'swaymsg', '-s', socket,
            '[app_id="screentra-cast-display-0"] kill',
        ],
        timeout=10,
        env=env,
    )
    if rc == 0:
        messages.append('display-0 browser surface closed')
    elif 'No matching node' in (out or err):
        messages.append('display-0 browser surface was already closed')
    else:
        return False, _bound_hardware_message(
            out or err or 'failed to close display-0 browser surface'
        )

    def _terminate_matching(pattern: str, label: str) -> tuple[bool, int, str]:
        rc, output, error = _run_list(
            ['pgrep', '-u', str(os.getuid()), '-f', pattern],
            timeout=5,
        )
        if rc not in {0, 1}:
            return False, 0, _bound_hardware_message(
                error or output or f'failed to find {label} (rc={rc})'
            )
        pids = []
        for raw_pid in (output or '').splitlines()[:16]:
            try:
                pid = int(raw_pid.strip())
            except ValueError:
                continue
            if 1 <= pid <= 4194304 and pid != os.getpid():
                pids.append(pid)
        for pid in pids:
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                continue
            except OSError as exc:
                return False, len(pids), _bound_hardware_message(
                    f'failed to stop {label} pid {pid}: {exc}'
                )
        return True, len(pids), ''

    browser_ok, browser_count, browser_message = _terminate_matching(
        r'chromium.*screentra-cast-display-0', 'display-0 browser'
    )
    if not browser_ok:
        return False, browser_message
    messages.append(f'display-0 browser process stopped ({browser_count})')

    renderer_ok, renderer_count, renderer_message = _terminate_matching(
        r'screentra-client-renderer\.py.*--port 3900', 'display-0 renderer'
    )
    if not renderer_ok:
        return False, renderer_message
    messages.append(f'display-0 renderer stopped ({renderer_count})')
    return True, _bound_hardware_message('; '.join(messages))


def start_display_renderer(display_index: int) -> tuple[bool, str]:
    """Start rendering for one display after a power-on transition."""
    messages = []
    for scope, unit_name in _display_renderer_units(display_index):
        if scope == 'system':
            ok, message = _system_display_renderer_action('start', unit_name)
        else:
            ok, message = systemctl_user('start', unit_name)
        messages.append(message)
        if not ok:
            return False, _bound_hardware_message('; '.join(messages))
    return True, _bound_hardware_message('; '.join(messages))


def _drm_output_enabled(connector: str) -> bool | None:
    """Return the kernel's DRM enabled state for a connector, or None when unknown."""
    if not re.fullmatch(r'[A-Za-z0-9-]{1,32}', connector or ''):
        return None
    try:
        for node in sorted(Path('/sys/class/drm').glob(f'card*-{connector}/enabled')):
            return node.read_text(errors='replace').strip().lower() == 'enabled'
    except OSError:
        pass
    return None


def wait_for_output_enabled(connector: str, timeout: float = 5.0, interval: float = 0.25) -> bool | None:
    """Wake-race fix: poll DRM until the re-enabled output reports 'enabled' (bounded)."""
    deadline = time.monotonic() + timeout
    while True:
        state = _drm_output_enabled(connector)
        if state is None or state or time.monotonic() >= deadline:
            return state
        time.sleep(interval)


def send_immediate_heartbeat(timeout: int = 25) -> tuple[bool, str]:
    """Wake-race fix: push one heartbeat to the server now so it sees the output as enabled again.

    The server marks a DRM-disabled (sleeping) display as disconnected until the next heartbeat; the heartbeat
    service only reports every ~30s, so a kiosk restarted right after wake could load the player page before the
    server knew the display was back. This re-runs the running heartbeat service's own command line with --once
    (same server/client-id/name/version), so no identity or settings are duplicated here.
    """
    try:
        rc, out, err = _run_list(['systemctl', 'show', 'screentra-client-heartbeat.service', '-p', 'MainPID', '--value'], timeout=5)
        pid = int((out or '0').strip() or 0)
        if rc != 0 or pid <= 1:
            return False, 'heartbeat service is not running'
        with open(f'/proc/{pid}/cmdline', 'rb') as stream:
            raw = stream.read(16384)
        argv = [a.decode('utf-8', errors='replace') for a in raw.split(b'\0') if a]
        if not any(os.path.basename(a) == 'screentra-client-heartbeat.py' for a in argv):
            return False, 'unexpected heartbeat service command line'
        if '--once' not in argv:
            argv.append('--once')
        result = subprocess.run(argv, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=timeout)
        return result.returncode == 0, f'immediate heartbeat rc={result.returncode}'
    except Exception as e:
        return False, _bound_hardware_message(f'immediate heartbeat skipped: {e}')


def prepare_display_wake(connector: str, details: dict) -> None:
    """Before restarting the renderer after a wake: wait for DRM enabled, then refresh the server's view."""
    enabled = wait_for_output_enabled(connector)
    hb_ok, hb_message = send_immediate_heartbeat()
    details['wake_output_enabled'] = enabled
    details['wake_heartbeat_sent'] = hb_ok
    details['wake_heartbeat_message'] = hb_message


def restart_display_renderer(display_index: int) -> tuple[bool, str]:
    """Refresh one display's rendering after an in-place power transition."""
    if display_index == 0:
        return restart_system_kiosk()
    return systemctl_user('restart', f'screentra-kiosk-browser@{display_index}.service')


def refresh_or_start_display_renderer(display_index: int) -> tuple[bool, str, str]:
    """Refresh an active renderer or start one that was suspended."""
    if display_renderer_active(display_index):
        ok, message = restart_display_renderer(display_index)
        return ok, message, 'restarted'
    ok, message = start_display_renderer(display_index)
    return ok, message, 'started'


def display_content_active(display_index: int) -> bool:
    """Return whether the display's browser/renderer content is running.

    Display 0 keeps the system kiosk unit (and Sway) alive across DPMS suspend,
    so unit state alone cannot tell whether Chromium and the renderer are up.
    """
    if display_index != 0:
        return display_renderer_active(display_index)
    rc, out, _ = _run_list(
        ['pgrep', '-u', str(os.getuid()), '-f', r'screentra-client-renderer\.py.*--port 3900'],
        timeout=5,
    )
    return rc == 0 and bool((out or '').strip())


def _sway_output_power_state(connector: str, env: dict[str, str]) -> str | None:
    """Return 'on'/'off' from Sway for one connector, or None when unknown."""
    socket = env.get('SWAYSOCK')
    if not socket or not shutil.which('swaymsg'):
        return None
    rc, out, _ = _run_list(
        ['swaymsg', '-s', socket, '-t', 'get_outputs'],
        timeout=10,
        env=env,
    )
    if rc != 0 or not out:
        return None
    try:
        outputs = json.loads(out)
    except json.JSONDecodeError:
        return None
    if not isinstance(outputs, list):
        return None
    for output in outputs[:MAX_WLR_OUTPUTS]:
        if not isinstance(output, dict) or output.get('name') != connector:
            continue
        if 'dpms' in output:
            return 'on' if output.get('dpms') else 'off'
        if 'power' in output:
            power = output.get('power')
            if isinstance(power, bool):
                return 'on' if power else 'off'
            if power in {'on', 'off'}:
                return str(power)
        if 'active' in output:
            return 'on' if output.get('active') else 'off'
        return None
    return None


def current_display_power_state(connector: str, env: dict[str, str] | None = None) -> str | None:
    """Best-effort current DPMS/KMS power state for a connector."""
    env = env or {}
    sway_state = _sway_output_power_state(connector, env)
    if sway_state in {'on', 'off'}:
        return sway_state
    drm_enabled = _drm_output_enabled(connector)
    if drm_enabled is True:
        return 'on'
    if drm_enabled is False:
        return 'off'
    return None


def apply_display_power(cache_dir: Path, display_index: int | None, state: str) -> tuple[bool, str, dict]:
    """Apply Linux DPMS/KMS power state and suspend/resume display rendering."""
    if display_index is None or display_index < 0 or display_index > 3:
        return False, 'a display index from 0 to 3 is required', {}
    if not isinstance(state, str) or state not in {'on', 'off'}:
        return False, 'display power state must be on or off', {}
    connector = _preview_connector(cache_dir, display_index)
    if not connector:
        return False, f'no connector is recorded for display {display_index}', {'display_index': display_index}
    # If the primary stack is not running there is no compositor IPC to wake;
    # start the complete stack first. During a normal suspend, the system kiosk
    # unit remains active and only its browser/renderer are stopped below.
    initial_env = _preview_wayland_env()
    if state == 'on' and (
        (display_index == 0 and not initial_env.get('SWAYSOCK'))
        or (display_index != 0 and not display_renderer_active(display_index))
    ):
        renderer_ok, renderer_message = start_display_renderer(display_index)
        details = {
            'display_index': display_index,
            'connector': connector,
            'state': state,
            'method': 'kiosk-stack-start',
            'renderer_started': renderer_ok,
            'renderer_start_message': renderer_message,
        }
        if not renderer_ok:
            return False, _bound_hardware_message(f'display renderer start failed: {renderer_message}'), details
        return True, _bound_hardware_message(f'display renderer started: {renderer_message}'), details

    env = initial_env
    current_state = current_display_power_state(connector, env)
    if current_state == state:
        details = {
            'display_index': display_index,
            'connector': connector,
            'state': state,
            'method': 'noop',
            'already_in_state': True,
        }
        content_active = display_content_active(display_index)
        if state == 'on':
            if content_active:
                details['renderer_restarted'] = False
                return True, 'display already on', details
            renderer_ok, renderer_message = start_display_renderer(display_index)
            details['renderer_started'] = renderer_ok
            details['renderer_start_message'] = renderer_message
            if not renderer_ok:
                return False, _bound_hardware_message(
                    f'display already on; renderer start failed: {renderer_message}'
                ), details
            return True, _bound_hardware_message(
                f'display already on; renderer started: {renderer_message}'
            ), details
        if not content_active:
            details['renderer_suspended'] = False
            return True, 'display already off', details
        # Output is already off, but Chromium/renderer are still running: finish
        # the suspend path below without treating this as a redundant no-op.

    if state == 'off' and display_index == 0:
        if not env.get('SWAYSOCK') or not shutil.which('swaymsg'):
            return False, 'active Sway compositor is required for Linux DPMS suspend', {
                'display_index': display_index,
                'connector': connector,
                'state': state,
                'method': 'sway-dpms',
                'stage': 'discover-compositor',
            }
        renderer_ok, renderer_message = suspend_primary_display_renderer(env)
        details = {
            'display_index': display_index,
            'connector': connector,
            'state': state,
            'method': 'sway-dpms',
            'renderer_suspended': renderer_ok,
            'renderer_suspend_message': renderer_message,
        }
        if not renderer_ok:
            return False, _bound_hardware_message(
                f'display renderer suspend failed: {renderer_message}'
            ), details
        rc, out, err = _run_list(
            ['swaymsg', '-s', env['SWAYSOCK'], 'output', connector, 'power', 'off'],
            timeout=10,
            env=env,
        )
        message = _bound_hardware_message(
            out or err or ('display powered off via Sway DPMS' if rc == 0 else 'Sway DPMS suspend failed')
        )
        details['return_code'] = rc
        if rc != 0:
            return False, message, details
        return True, _bound_hardware_message(f'{message}; renderer suspended'), details

    requested = '--on' if state == 'on' else '--off'
    if state == 'on' and env.get('SWAYSOCK') and shutil.which('swaymsg'):
        enable_rc, enable_out, enable_err = _run_list(
            ['wlr-randr', '--output', connector, '--on'],
            timeout=10,
            env=env,
        )
        if enable_rc != 0:
            message = _bound_hardware_message(
                enable_out or enable_err or 'failed to re-enable output before Sway DPMS wake'
            )
            return False, message, {
                'display_index': display_index,
                'connector': connector,
                'state': state,
                'method': 'wlr-randr+sway-dpms',
                'stage': 'enable-output',
                'enable_return_code': enable_rc,
            }
        rc, out, err = _run_list(
            ['swaymsg', '-s', env['SWAYSOCK'], 'output', connector, 'power', 'on'],
            timeout=10,
            env=env,
        )
        message = _bound_hardware_message(
            out or err or ('display powered on via Sway DPMS' if rc == 0 else 'Sway DPMS wake failed')
        )
        details = {
            'display_index': display_index,
            'connector': connector,
            'state': state,
            'method': 'wlr-randr+sway-dpms',
            'enable_return_code': enable_rc,
            'return_code': rc,
        }
        if rc != 0:
            return False, message, details
        prepare_display_wake(connector, details)
        if display_index == 0:
            renderer_ok, renderer_message = restart_display_renderer(display_index)
            renderer_action = 'restarted'
        else:
            renderer_ok, renderer_message, renderer_action = refresh_or_start_display_renderer(display_index)
        details[f'renderer_{renderer_action}'] = renderer_ok
        details[f'renderer_{renderer_action}_message'] = renderer_message
        if not renderer_ok:
            return False, _bound_hardware_message(
                f'{message}; renderer {renderer_action} failed: {renderer_message}'
            ), details
        return True, _bound_hardware_message(f'{message}; renderer {renderer_action}'), details
    rc, out, err = _run_list(
        ['wlr-randr', '--output', connector, requested],
        timeout=10,
        env=env,
    )
    message = _bound_hardware_message(out or err or ('display enabled' if state == 'on' else 'display disabled'))
    details = {
        'display_index': display_index,
        'connector': connector,
        'state': state,
        'method': 'wlr-randr',
        'return_code': rc,
    }
    if rc != 0:
        return False, message, details
    if state == 'off':
        renderer_ok, renderer_message = stop_display_renderer(display_index)
        details['renderer_stopped'] = renderer_ok
        details['renderer_stop_message'] = renderer_message
        if not renderer_ok:
            return False, _bound_hardware_message(
                f'{message}; renderer suspend failed: {renderer_message}'
            ), details
        return True, _bound_hardware_message(f'{message}; renderer suspended'), details
    prepare_display_wake(connector, details)
    renderer_ok, renderer_message, renderer_action = refresh_or_start_display_renderer(display_index)
    details[f'renderer_{renderer_action}'] = renderer_ok
    details[f'renderer_{renderer_action}_message'] = renderer_message
    if not renderer_ok:
        return False, _bound_hardware_message(
            f'{message}; renderer {renderer_action} failed: {renderer_message}'
        ), details
    return True, _bound_hardware_message(f'{message}; renderer {renderer_action}'), details


def sync_display_renderer_power_state(display_index: int | None, state: str) -> tuple[bool, str, dict]:
    """Match renderer state to a successful DDC/CEC power transition."""
    if display_index is None:
        return True, 'display renderer state unchanged because display index is unavailable', {}
    if state == 'off':
        ok, message = stop_display_renderer(display_index)
        return ok, message, {'renderer_stopped': ok, 'renderer_stop_message': message}
    if state == 'on' and not display_renderer_active(display_index):
        ok, message = start_display_renderer(display_index)
        return ok, message, {'renderer_started': ok, 'renderer_start_message': message}
    return True, 'display renderer already active', {'renderer_started': False}


def _upload_preview_frame(server: str, client_id: str, display_index: int, frame: bytes, cache_dir: Path) -> tuple[bool, str]:
    token = _preview_token(cache_dir)
    if not token:
        return False, 'client authentication token is unavailable'
    url = (server.rstrip('/') + '/clients/' + urllib.request.quote(client_id, safe='') +
           '/screenshot?display=' + str(display_index))
    request = urllib.request.Request(
        url,
        data=frame,
        method='POST',
        headers={
            'Content-Type': 'image/png',
            'X-SCREENTRA-CLIENT-TOKEN': token,
        },
    )
    try:
        with urlopen_ripley(request, timeout=20, cache_dir=cache_dir) as response:
            if response.status not in (200, 204):
                return False, f'upload returned HTTP {response.status}'
        return True, ''
    except Exception as exc:
        return False, f'upload failed: {exc}'


MAX_PREVIEW_FRAME_BYTES = 16 * 1024 * 1024
MAX_WLR_JSON_BYTES = 1 << 20
MAX_WLR_OUTPUTS = 32


def _require_bounded_text(value: str, maximum: int) -> str:
    if not isinstance(value, str) or len(value.encode('utf-8')) > maximum:
        raise ValueError('process text exceeds its bound')
    return value


def _bounded_check_output(args: list[str], maximum: int, timeout: float, env: dict[str, str] | None = None) -> str:
    process = subprocess.Popen(
        args,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        env=env,
    )
    assert process.stdout is not None
    chunks: list[bytes] = []
    total = 0
    deadline = time.monotonic() + timeout
    try:
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise subprocess.TimeoutExpired(args, timeout)
            ready, _, _ = select.select([process.stdout], [], [], remaining)
            if not ready:
                raise subprocess.TimeoutExpired(args, timeout)
            chunk = os.read(process.stdout.fileno(), min(65536, maximum + 1 - total))
            if not chunk:
                break
            total += len(chunk)
            if total > maximum:
                raise ValueError('process output exceeds its bound')
            chunks.append(chunk)
        remaining = deadline - time.monotonic()
        returncode = process.wait(timeout=max(remaining, 0.001))
        if returncode != 0:
            raise subprocess.CalledProcessError(returncode, args)
        return b''.join(chunks).decode('utf-8')
    except BaseException:
        if process.poll() is None:
            process.kill()
        try:
            process.wait(timeout=1)
        except Exception:
            pass
        raise
    finally:
        process.stdout.close()


def _bounded_capture_stdout(args: list[str], maximum: int, timeout: float, env: dict[str, str] | None = None) -> tuple[int, bytes]:
    process = subprocess.Popen(
        args,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        env=env,
    )
    assert process.stdout is not None
    chunks: list[bytes] = []
    total = 0
    deadline = time.monotonic() + timeout
    try:
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise subprocess.TimeoutExpired(args, timeout)
            ready, _, _ = select.select([process.stdout], [], [], remaining)
            if not ready:
                raise subprocess.TimeoutExpired(args, timeout)
            chunk = os.read(process.stdout.fileno(), min(65536, maximum + 1 - total))
            if not chunk:
                break
            total += len(chunk)
            if total > maximum:
                raise ValueError('process output exceeds its bound')
            chunks.append(chunk)
        remaining = deadline - time.monotonic()
        returncode = process.wait(timeout=max(remaining, 0.001))
        return returncode, b''.join(chunks)
    except BaseException:
        if process.poll() is None:
            process.kill()
        try:
            process.wait(timeout=1)
        except Exception:
            pass
        raise
    finally:
        process.stdout.close()


def _validate_preview_frame(frame: bytes) -> bytes:
    if not isinstance(frame, bytes) or not frame or len(frame) > MAX_PREVIEW_FRAME_BYTES:
        raise ValueError('preview frame is not bounded')
    return frame


def run_preview_loop(server: str, client_id: str, cache_dir: Path, display_index: int, interval: int, duration: int) -> int:
    """Capture one physical Wayland display until stopped or the session expires."""
    pid_path = _preview_pid_path(cache_dir, display_index)
    state_path = _preview_state_path(cache_dir, display_index)
    connector = _preview_connector(cache_dir, display_index)
    if shutil.which('grim') is None:
        _write_preview_state(cache_dir, display_index, {'status': 'unavailable', 'message': 'grim is not installed'})
        return 1
    if not connector:
        _write_preview_state(cache_dir, display_index, {'status': 'unavailable', 'message': 'physical display connector is unavailable'})
        return 1
    started = time.time()
    _write_preview_state(cache_dir, display_index, {'status': 'starting', 'connector': connector, 'started_at': started})
    try:
        while time.time() - started < duration:
            command = ['grim', '-o', connector, '-']
            try:
                if _WATCHDOG is not None:
                    with _WATCHDOG.capture_lock(cache_dir, display_index, timeout=5.0):
                        returncode, frame = _bounded_capture_stdout(
                            command, MAX_PREVIEW_FRAME_BYTES, 20, env=_preview_wayland_env()
                        )
                else:
                    returncode, frame = _bounded_capture_stdout(
                        command, MAX_PREVIEW_FRAME_BYTES, 20, env=_preview_wayland_env()
                    )
            except ValueError:
                _write_preview_state(cache_dir, display_index, {'status': 'unavailable', 'connector': connector, 'message': 'grim capture exceeded the preview frame bound'})
                time.sleep(interval)
                continue
            except Exception as exc:
                _write_preview_state(cache_dir, display_index, {'status': 'error', 'connector': connector, 'message': f'capture failed: {_bound_hardware_message(str(exc))}'})
                time.sleep(interval)
                continue
            try:
                frame = _validate_preview_frame(frame)
            except ValueError:
                _write_preview_state(cache_dir, display_index, {'status': 'unavailable', 'connector': connector, 'message': 'grim capture exceeded the preview frame bound'})
                time.sleep(interval)
                continue
            if returncode != 0:
                _write_preview_state(cache_dir, display_index, {'status': 'unavailable', 'connector': connector, 'message': 'grim could not capture the display'})
                time.sleep(interval)
                continue
            if _WATCHDOG is not None:
                try:
                    _WATCHDOG.write_preview_frame(cache_dir, display_index, frame)
                except Exception:
                    pass
            ok, message = _upload_preview_frame(
                _shared_current_server_url(server), client_id, display_index, frame, cache_dir
            )
            if ok:
                _write_preview_state(cache_dir, display_index, {
                    'status': 'streaming', 'connector': connector, 'started_at': started,
                    'last_frame_at': time.time(), 'bytes': len(frame),
                })
            else:
                _write_preview_state(cache_dir, display_index, {'status': 'error', 'connector': connector, 'message': message})
            time.sleep(interval)
    finally:
        try:
            if _read_bounded_text(pid_path, 64).strip() == str(os.getpid()):
                pid_path.unlink()
        except Exception:
            pass
        try:
            state = _read_json_file(state_path, {})
            state.update({'status': 'stopped', 'stopped_at': time.time()})
            _write_preview_state(cache_dir, display_index, state)
        except Exception:
            pass
    return 0


def _validate_preview_pid(value: str) -> int:
    if not isinstance(value, str) or re.fullmatch(r'[1-9][0-9]{0,6}', value) is None:
        raise ValueError('preview process id is invalid')
    pid = int(value)
    if pid > 4_194_304:
        raise ValueError('preview process id is outside the supported range')
    return pid


def _preview_process_alive(pid_path: Path) -> bool:
    try:
        pid = _validate_preview_pid(_read_bounded_text(pid_path, 64).strip())
        os.kill(pid, 0)
        return True
    except Exception:
        return False


def start_display_preview(ctx: dict, display_index: int, payload: dict) -> tuple[bool, str, dict]:
    if not isinstance(payload, dict):
        return False, 'preview payload must be an object', {}
    cache_dir = Path(ctx['cache_dir'])
    _ensure_real_directory(cache_dir, create=True)
    if shutil.which('grim') is None:
        message = 'grim is not installed on this client'
        _write_preview_state(cache_dir, display_index, {'status': 'unavailable', 'message': message})
        return False, message, {'display_index': display_index}
    if _preview_connector(cache_dir, display_index) is None:
        message = 'physical display connector is unavailable'
        _write_preview_state(cache_dir, display_index, {'status': 'unavailable', 'message': message})
        return False, message, {'display_index': display_index}
    pid_path = _preview_pid_path(cache_dir, display_index)
    if _preview_process_alive(pid_path):
        return True, 'display preview is already running', {'display_index': display_index}
    try:
        raw_interval = payload.get('interval_seconds', 5)
        raw_duration = payload.get('duration_seconds', 120)
        if any(isinstance(value, bool) or not isinstance(value, int) for value in (raw_interval, raw_duration)):
            raise ValueError
        interval = max(1, min(raw_interval, 30))
        duration = max(10, min(raw_duration, 300))
    except (TypeError, ValueError, OverflowError):
        return False, 'preview interval and duration must be numeric', {}
    command = [
        sys.executable, str(Path(__file__).resolve()), '--preview-loop',
        '--server', _shared_current_server_url(ctx['server']), '--client-id', ctx['client_id'],
        '--cache-dir', str(cache_dir), '--display-index', str(display_index),
        '--preview-interval', str(interval), '--preview-duration', str(duration),
    ]
    try:
        process = subprocess.Popen(
            command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL, start_new_session=True,
        )
        _atomic_write_text(pid_path, str(process.pid))
        time.sleep(0.05)
        if process.poll() is not None:
            state = _read_json_file(_preview_state_path(cache_dir, display_index), {})
            try:
                pid_path.unlink()
            except FileNotFoundError:
                pass
            return False, state.get('message') or 'display preview process exited immediately', state
        return True, 'display preview started', {'display_index': display_index, 'interval_seconds': interval, 'duration_seconds': duration}
    except Exception as exc:
        return False, f'display preview could not start: {_bound_hardware_message(str(exc))}', {}


def _terminate_preview_process(pid: int, timeout: float = 2.0) -> bool:
    """Terminate a preview child and reap it before reporting success."""
    deadline = time.monotonic() + max(0.1, min(timeout, 10.0))
    try:
        os.kill(pid, signal.SIGTERM)
    except ProcessLookupError:
        return True
    except OSError:
        return False
    while time.monotonic() < deadline:
        try:
            waited, _ = os.waitpid(pid, os.WNOHANG)
            if waited == pid:
                return True
        except ChildProcessError:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                return True
            except OSError:
                return False
        except OSError:
            return False
        time.sleep(0.05)
    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        return True
    except OSError:
        return False
    while time.monotonic() < deadline + 1.0:
        try:
            waited, _ = os.waitpid(pid, os.WNOHANG)
            if waited == pid:
                return True
        except ChildProcessError:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                return True
            except OSError:
                return False
        except OSError:
            return False
        time.sleep(0.05)
    return False


def stop_display_preview(ctx: dict, display_index: int) -> tuple[bool, str, dict]:
    cache_dir = Path(ctx['cache_dir'])
    pid_path = _preview_pid_path(cache_dir, display_index)
    try:
        pid = _validate_preview_pid(_read_bounded_text(pid_path, 64).strip())
    except Exception:
        pid = None
    if pid is not None and not _terminate_preview_process(pid):
        return False, 'display preview could not stop before its timeout', {}
    try:
        pid_path.unlink()
    except FileNotFoundError:
        pass
    _write_preview_state(cache_dir, display_index, {'status': 'stopped', 'stopped_at': time.time()})
    return True, 'display preview stopped', {'display_index': display_index}


def fetch_config(server: str, client_id: str, cache_dir: Path, display_index: int | None = None) -> bool:
    token = _preview_token(cache_dir)
    if not token:
        print('config refresh skipped: client authentication token is unavailable', flush=True)
        return False
    if display_index is None:
        url = server.rstrip('/') + '/api/clients/' + urllib.request.quote(client_id, safe='') + '/config'
        target = 'assigned-layout.json'
    else:
        url = (server.rstrip('/') + '/api/clients/' + urllib.request.quote(client_id, safe='') +
               '/displays/' + str(display_index) + '/config')
        target = f'assigned-layout-display-{display_index}.json'
    try:
        request = urllib.request.Request(
            url,
            headers={'X-SCREENTRA-CLIENT-TOKEN': token},
        )
        with urlopen_ripley(request, timeout=10, cache_dir=cache_dir) as r:
            data = json.loads(_read_bounded_response(r, MAX_SERVER_RESPONSE_BYTES))
        # The server display-config payload does not include local-admin theme.
        try:
            previous = _read_json_file(cache_dir / 'client-config.json', {})
            if previous.get('theme'):
                data['theme'] = previous['theme']
        except Exception:
            pass
        _ensure_real_directory(cache_dir, create=True)
        # Keep the complete response for heartbeat acknowledgement. Secondary
        # displays retain their own metadata; their layout cache remains layout-only
        # for the local renderer.
        if display_index is None or display_index == 0:
            _atomic_write_text(Path(cache_dir, 'client-config.json'), json.dumps(data, indent=2))
        else:
            _atomic_write_text(Path(cache_dir, f'display-config-{display_index}.json'), json.dumps(data, indent=2))
        if data.get('layout') is not None:
            _atomic_write_text(Path(cache_dir, target), json.dumps(data['layout'], indent=2))
            if display_index in (None, 0):
                _atomic_write_text(Path(cache_dir, 'assigned-layout.json'), json.dumps(data['layout'], indent=2))
        else:
            # Clear stale per-display and legacy display-0 layout caches when assignment is cleared.
            stale_files = [Path(cache_dir, target)]
            if display_index in (None, 0):
                stale_files.append(Path(cache_dir, 'assigned-layout.json'))
            for stale in stale_files:
                try:
                    stale.unlink()
                except FileNotFoundError:
                    pass
        return True
    except Exception as e:
        print(f'config refresh failed: {e}', flush=True)
        return False


def fetch_all_display_configs(server: str, client_id: str, cache_dir: Path) -> bool:
    """Refresh all known display layout caches after a scene/multi-display publish."""
    try:
        url = server.rstrip('/') + '/api/clients/' + urllib.request.quote(client_id, safe='') + '/displays'
        token = _preview_token(cache_dir)
        if not token:
            raise RuntimeError('client authentication token is unavailable')
        request = urllib.request.Request(
            url,
            headers={'X-SCREENTRA-CLIENT-TOKEN': token},
        )
        with urlopen_ripley(request, timeout=10, cache_dir=cache_dir) as r:
            displays = json.loads(_read_bounded_response(r, MAX_SERVER_RESPONSE_BYTES))
        ok = True
        seen = set()
        for d in displays:
            idx = d.get('display_index')
            if idx is None:
                continue
            try:
                idx = int(idx)
            except Exception:
                continue
            seen.add(idx)
            ok = fetch_config(server, client_id, cache_dir, display_index=idx) and ok
        # For known stale per-display caches not reported anymore, leave them alone;
        # heartbeat/display detection owns lifecycle. Missing assignment for a reported
        # display is cleared by fetch_config(display_index=idx).
        return ok
    except Exception as e:
        print(f'all-display config refresh failed: {e}', flush=True)
        return False


def _write_update_request_marker(path: Path, marker: dict) -> None:
    parent = path.parent
    metadata = os.lstat(parent)
    if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
        raise ValueError('update request parent is not a real directory')
    raw = json.dumps(marker, separators=(',', ':'), allow_nan=False).encode('utf-8')
    if len(raw) > 4096:
        raise ValueError('client update refused: request marker is too large')
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=f'.{path.name}.', suffix='.tmp', dir=str(parent)
    )
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, 'wb') as handle:
            handle.write(raw)
        os.chmod(temporary, 0o600)
        os.replace(temporary, path)
        temporary = None
    finally:
        if temporary is not None:
            try:
                temporary.unlink()
            except FileNotFoundError:
                pass


def update_client(server: str, client_id: str, cache_dir: Path, payload: dict | None) -> tuple[bool, str, dict]:
    """Request the root-owned verifier; never download or execute as the player."""
    payload = payload or {}
    if not isinstance(payload, dict):
        return False, 'Client update payload must be an object', {}
    request_path = Path('/var/lib/screentra-cast/update/request')
    details = {'request_path': str(request_path), 'client_id': client_id or None}
    if payload.get('dry_run'):
        details['dry_run'] = True
        return True, 'would request the root-owned signed updater', details
    if not request_path.parent.is_dir():
        return False, 'client update request failed: root updater directory is unavailable', details
    marker = {
        'requested_at': datetime.datetime.now(datetime.timezone.utc).isoformat().replace('+00:00', 'Z'),
        'client_id': client_id or '',
        'reason': 'server-command',
    }
    command_id = payload.get('command_id') if isinstance(payload, dict) else None
    if isinstance(command_id, str) and command_id and len(command_id) <= 128:
        marker['command_id'] = command_id
    try:
        _write_update_request_marker(request_path, marker)
        return True, 'verified root client updater requested', details
    except Exception as e:
        details['error'] = _bound_hardware_message(str(e))
        return False, f'client update request failed: {_bound_hardware_message(str(e))}', details


def execute(action: str, payload: dict | None, ctx: dict) -> dict:
    """Run a single command and return a result dict."""
    started = datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None).isoformat() + 'Z'
    if action == 'client_service_status':
        try:
            request = _STATUS_REQUEST_ADMISSION.validate_status_request(payload)
            evidence = _STATUS_REQUEST_ADMISSION.build_status_request_evidence(request)
        except ValueError as exc:
            return {
                'action': action, 'ok': False, 'code': 'invalid_payload',
                'execution_enabled': False, 'message': str(exc), 'started_at': started,
            }
        return {
            'action': action, 'ok': True, 'code': 'execution_disabled',
            'execution_enabled': False, 'state': 'disabled',
            'message': 'client service runtime execution is disabled',
            'details': dict(evidence),
            'started_at': started,
        }
    if action == 'client_service_rollback_request':
        try:
            request = _ROLLBACK_REQUEST_ADMISSION.validate_rollback_request(payload)
            evidence = _ROLLBACK_REQUEST_ADMISSION.build_rollback_request_evidence(request)
        except ValueError as exc:
            return {
                'action': action, 'ok': False, 'code': 'invalid_payload',
                'execution_enabled': False, 'message': str(exc), 'started_at': started,
            }
        return {
            'action': action, 'ok': False, 'code': 'execution_disabled',
            'execution_enabled': False, 'state': 'disabled',
            'status': evidence['status'],
            'message': 'client service rollback is disabled',
            'details': dict(evidence),
            'started_at': started,
        }
    if action == 'client_service_transcribe_request':
        try:
            request = _TRANSCRIPTION_REQUEST_ADMISSION.validate_transcription_request(payload)
            evidence = _TRANSCRIPTION_REQUEST_ADMISSION.build_transcription_request_evidence(request)
        except ValueError as exc:
            return {
                'action': action, 'ok': False, 'code': 'invalid_payload',
                'execution_enabled': False, 'message': str(exc), 'started_at': started,
            }
        details = dict(evidence)
        details.update({'audio_bytes': 0, 'transcript': None})
        return {
            'action': action, 'ok': False, 'code': 'execution_disabled',
            'execution_enabled': False, 'state': 'disabled', 'status': evidence['status'],
            'message': 'client service transcription is disabled',
            'details': details,
            'started_at': started,
        }
    payload = {} if payload is None else payload
    if not isinstance(payload, dict):
        return {'action': action, 'ok': False, 'code': 'invalid_payload', 'message': 'client command payload must be an object', 'started_at': started}
    if action not in ALLOWED_CLIENT_COMMAND_ACTIONS:
        return {
            'action': action, 'ok': False, 'code': 'unsupported_action',
            'execution_enabled': False, 'message': f'unknown action: {action}',
            'started_at': started,
        }
    raw_display_index = payload.get('display_index')
    if raw_display_index is None:
        display_index = None
    else:
        try:
            display_index = _validate_display_index(raw_display_index)
        except ValueError as exc:
            return {'action': action, 'ok': False, 'code': 'invalid_payload', 'message': str(exc), 'started_at': started}
    has_user = has_systemctl_user()

    def unit(base: str) -> str:
        return f'{base}@{display_index}.service' if display_index is not None else f'{base}.service'

    if action == 'restart_renderer':
        if has_user:
            ok, msg = systemctl_user('restart', unit('screentra-client-renderer'))
            if ok:
                return {'action': action, 'display_index': display_index, 'ok': True, 'message': msg, 'started_at': started}
        ok, msg = restart_system_kiosk()
        return {'action': action, 'display_index': display_index, 'ok': ok,
                'message': (f'kiosk service restarted; renderer display {display_index if display_index is not None else 0} refreshed'
                            if ok else f'renderer restart failed: {msg}'), 'details': {'scope': 'client_kiosk_service', 'systemd_message': msg}, 'started_at': started}

    if action == 'restart_kiosk':
        if has_user:
            ok, msg = systemctl_user('restart', unit('screentra-kiosk-browser'))
            if ok:
                return {'action': action, 'display_index': display_index, 'ok': True, 'message': msg, 'started_at': started}
        ok, msg = restart_system_kiosk()
        return {'action': action, 'display_index': display_index, 'ok': ok,
                'message': 'kiosk service restarted' if ok else f'kiosk restart failed: {msg}',
                'details': {'scope': 'client_kiosk_service', 'systemd_message': msg}, 'started_at': started}

    # Alias used by the touchscreen selection flow. Forward to the display-scoped
    # kiosk restart unit so the queued action is no longer dropped as unknown.
    if action == 'restart_kiosk_display':
        if has_user:
            ok, msg = systemctl_user('restart', unit('screentra-kiosk-browser'))
            if ok:
                return {'action': 'restart_kiosk', 'display_index': display_index, 'ok': True, 'message': msg, 'started_at': started}
        ok, msg = restart_system_kiosk()
        return {'action': 'restart_kiosk', 'display_index': display_index, 'ok': ok,
                'message': 'kiosk service restarted' if ok else f'kiosk restart failed: {msg}',
                'details': {'scope': 'client_kiosk_service', 'systemd_message': msg}, 'started_at': started}

    if action == 'reload_layout':
        cache_path = Path(ctx['cache_dir']) / 'client-config.json'
        requested_orientation = payload.get('orientation')
        try:
            if requested_orientation is not None and not isinstance(requested_orientation, str):
                raise ValueError('orientation must be a string')
            all_displays = _validate_optional_bool(payload.get('all_displays', False), 'all_displays')
        except ValueError as exc:
            return {'action': action, 'display_index': display_index, 'ok': False, 'code': 'invalid_payload', 'message': str(exc), 'started_at': started}
        if requested_orientation is not None and requested_orientation not in {'normal', 'flipped', 'rotated_left', 'rotated_right'}:
            return {'action': action, 'display_index': display_index, 'ok': False, 'message': 'invalid orientation', 'started_at': started}
        try:
            before_orientation = _read_json_file(cache_path, {}).get('orientation', 'normal')
        except Exception:
            before_orientation = 'normal'
        if all_displays or display_index is None:
            ok = fetch_all_display_configs(ctx['server'], ctx['client_id'], Path(ctx['cache_dir']))
            after_orientation = before_orientation
            try:
                after_orientation = _read_json_file(cache_path, {}).get('orientation', 'normal')
            except Exception:
                pass
            restarted = False
            restart_message = ''
            if ok and (after_orientation != before_orientation or (requested_orientation is not None and after_orientation == requested_orientation)):
                rc, out, err = _restart_kiosk(0)
                restarted = rc == 0
                restart_message = _bound_hardware_message(out or err)
            return {'action': action, 'display_index': display_index, 'all_displays': True, 'ok': ok and (restarted or (after_orientation == before_orientation and requested_orientation is None)), 'orientation_changed': after_orientation != before_orientation or requested_orientation is not None, 'kiosk_restarted': restarted, 'message': 'all display configs re-fetched' + ('; kiosk restarted for orientation change' if restarted else (': ' + restart_message if restart_message else '')), 'started_at': started}
        ok = fetch_config(ctx['server'], ctx['client_id'], Path(ctx['cache_dir']), display_index=display_index)
        after_orientation = before_orientation
        try:
            after_orientation = _read_json_file(cache_path, {}).get('orientation', 'normal')
        except Exception:
            pass
        restarted = False
        restart_message = ''
        if ok and (after_orientation != before_orientation or (requested_orientation is not None and after_orientation == requested_orientation)):
            restart_index = display_index if display_index is not None else 0
            rc, out, err = _restart_kiosk(restart_index)
            restarted = rc == 0
            restart_message = _bound_hardware_message(out or err)
        return {'action': action, 'display_index': display_index, 'ok': ok and (restarted or (after_orientation == before_orientation and requested_orientation is None)), 'orientation_changed': after_orientation != before_orientation or requested_orientation is not None, 'kiosk_restarted': restarted, 'message': 'config re-fetched' + ('; kiosk restarted for orientation change' if restarted else (': ' + restart_message if restart_message else '')), 'started_at': started}

    if action == 'refresh_cache':
        try:
            all_displays = _validate_optional_bool(payload.get('all_displays', False), 'all_displays')
        except ValueError as exc:
            return {'action': action, 'display_index': display_index, 'ok': False, 'code': 'invalid_payload', 'message': str(exc), 'started_at': started}
        if all_displays or display_index is None:
            ok = fetch_all_display_configs(ctx['server'], ctx['client_id'], Path(ctx['cache_dir']))
            return {'action': action, 'display_index': display_index, 'all_displays': True, 'ok': ok, 'message': 'all display caches refreshed' if ok else 'one or more display cache refreshes failed', 'started_at': started}
        ok = fetch_config(ctx['server'], ctx['client_id'], Path(ctx['cache_dir']), display_index=display_index)
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': 'cache refreshed' if ok else 'cache refresh failed', 'started_at': started}

    if action == 'pull_logs':
        if _DIAGNOSTICS is None:
            return {'action': action, 'ok': False, 'message': 'diagnostics helper is unavailable', 'started_at': started}
        try:
            details = _DIAGNOSTICS.pull_logs(ctx, command_id=ctx.get('command_id'))
            return {
                'action': action,
                'ok': True,
                'message': details.get('message') or 'diagnostics bundle uploaded',
                'bundle_id': details.get('bundle_id'),
                'size_bytes': details.get('size_bytes'),
                'included_sources': details.get('included_sources') or [],
                'redaction_count': details.get('redaction_count') or 0,
                'warnings': details.get('warnings') or [],
                'sha256': details.get('sha256'),
                'started_at': started,
            }
        except Exception as exc:
            return {'action': action, 'ok': False, 'message': f'pull_logs failed: {exc}', 'started_at': started}

    if action == 'clear_cache':
        if _DIAGNOSTICS is None:
            return {'action': action, 'ok': False, 'message': 'diagnostics helper is unavailable', 'started_at': started}

        def _reload_after_clear():
            ok = fetch_all_display_configs(ctx['server'], ctx['client_id'], Path(ctx['cache_dir']))
            restarted = True
            for index in range(0, 8):
                rc, _out, _err = _restart_kiosk(index)
                if rc != 0 and index == 0:
                    restarted = False
            if has_systemctl_user():
                sys_ok, _msg = systemctl_user('restart', 'screentra-client-renderer@0.service')
                restarted = restarted and sys_ok
            return ok and restarted

        try:
            details = _DIAGNOSTICS.clear_cache(ctx, reload_fn=_reload_after_clear)
            return {
                'action': action,
                'ok': bool(details.get('ok')),
                'message': details.get('message') or 'cache cleared',
                'files_removed': details.get('files_removed') or 0,
                'bytes_removed': details.get('bytes_removed') or 0,
                'warnings': details.get('warnings') or [],
                'started_at': started,
            }
        except Exception as exc:
            return {'action': action, 'ok': False, 'message': f'clear_cache failed: {exc}', 'started_at': started}

    if action == 'update_client':
        update_payload = dict(payload or {})
        if ctx.get('command_id') and 'command_id' not in update_payload:
            update_payload['command_id'] = ctx.get('command_id')
        ok, msg, details = update_client(ctx['server'], ctx['client_id'], Path(ctx['cache_dir']), update_payload)
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'set_display_count':
        ok, msg, details = apply_display_count(Path(ctx['cache_dir']), payload.get('max_displays'))
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'set_touch_binding':
        try:
            ok, msg, details = apply_touch_binding(Path(ctx['cache_dir']), payload)
        except (TypeError, ValueError, OverflowError) as exc:
            return {'action': action, 'display_index': display_index, 'ok': False, 'code': 'invalid_payload', 'message': str(exc), 'started_at': started}
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'bluetooth_scan':
        ok, msg, details = bluetooth_scan(payload)
        return {'action': action, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'bluetooth_connect':
        ok, msg, details = bluetooth_connect(payload)
        return {'action': action, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'audio_list':
        ok, msg, details = audio_list()
        return {'action': action, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'audio_set_default':
        ok, msg, details = audio_set_default(payload)
        return {'action': action, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'audio_set_volume':
        ok, msg, details = audio_set_volume(payload)
        return {'action': action, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'restart_client':
        ok, msg, details = restart_client()
        return {'action': action, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'start_display_preview':
        if display_index is None or display_index < 0 or display_index > 3:
            return {'action': action, 'ok': False, 'message': 'a display index from 0 to 3 is required', 'started_at': started}
        ok, msg, details = start_display_preview(ctx, display_index, payload)
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'stop_display_preview':
        if display_index is None or display_index < 0 or display_index > 3:
            return {'action': action, 'ok': False, 'message': 'a display index from 0 to 3 is required', 'started_at': started}
        ok, msg, details = stop_display_preview(ctx, display_index)
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    # ── Scheduled DDC display settings ────────────────────────────────────────
    if action == 'display_settings':
        try:
            validate_pending_command({'client_id': ctx.get('client_id', ''), 'action': action, 'payload': payload}, ctx.get('client_id', ''))
        except ValueError as exc:
            return {'action': action, 'display_index': display_index, 'ok': False, 'code': 'invalid_payload', 'message': str(exc), 'started_at': started}
        results = []
        for field, vcp in (('brightness', '10'), ('contrast', '12')):
            if field not in payload:
                continue
            ok, msg = apply_ddc_control(vcp, payload[field])
            results.append({'setting': field, 'vcp': vcp, 'value': payload[field], 'ok': ok, 'message': msg})
        succeeded = sum(1 for result in results if result['ok'])
        ok = succeeded == len(results)
        return {
            'action': action, 'display_index': display_index, 'ok': ok,
            'partial': 0 < succeeded < len(results), 'message': 'DDC display settings applied' if ok else ('DDC display settings partially applied' if succeeded else 'DDC display settings failed'),
            'details': {'settings': results, **{result['setting']: result for result in results}}, 'started_at': started,
        }

    if action == 'display_power':
        state = payload.get('state')
        ok, message, details = apply_display_power(Path(ctx['cache_dir']), display_index, state)
        if ok and _WATCHDOG is not None and display_index is not None and state in {'on', 'off'}:
            try:
                _WATCHDOG.record_display_power_intent(Path(ctx['cache_dir']), display_index, state, 'display_power')
            except Exception:
                pass
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': message, 'details': details, 'started_at': started}

    # ── Display control (DDC/CI + CEC) ────────────────────────────────────────
    if action == 'ddc_set':
        # payload: { "vcp": "10", "value": 50 }  brightness
        # or { "vcp": "D6", "value": 1 }          power on OSD addr 0
        # optional: { "bus": "1" }                specific display bus
        # optional: { "has_layout": true }        retry detect if display not found
        try:
            raw_vcp = payload.get('vcp', '')
            if isinstance(raw_vcp, int) and not isinstance(raw_vcp, bool):
                vcp = 'D6' if raw_vcp == 6 else str(raw_vcp)
            else:
                vcp = raw_vcp
            value = _bounded_integer_input(payload.get('value', 0), 0, 65535, 'DDC value')
            bus = payload.get('bus')
            has_layout = payload.get('has_layout', False)
            if not isinstance(vcp, str) or (bus is not None and not isinstance(bus, str)) or not isinstance(has_layout, bool):
                raise ValueError('invalid DDC payload')
            ok, msg = apply_ddc_control(vcp, value, bus=bus, has_layout=has_layout)
        except (TypeError, ValueError, OverflowError) as exc:
            return {'action': action, 'display_index': display_index, 'ok': False, 'code': 'invalid_payload', 'message': str(exc), 'started_at': started}
        details = {}
        if ok and vcp.lower() in {'6', 'd6'} and value in {1, 2, 3, 4}:
            render_state = 'on' if value == 1 else 'off'
            render_ok, render_message, render_details = sync_display_renderer_power_state(display_index, render_state)
            details.update(render_details)
            details['render_state'] = render_state
            if ok and _WATCHDOG is not None and display_index is not None:
                try:
                    _WATCHDOG.record_display_power_intent(
                        Path(ctx['cache_dir']), display_index, render_state, 'ddc_set'
                    )
                except Exception:
                    pass
            if not render_ok:
                return {
                    'action': action, 'display_index': display_index, 'ok': False,
                    'partial': True, 'message': f'{msg}; renderer transition failed: {render_message}',
                    'details': details, 'started_at': started,
                }
            msg = f'{msg}; {render_message}'
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'cec_send':
        # payload: { "cmd": "pow 0" }   power on OSD addr 0
        # or { "cmd": "standby 0" }    standby/off OSD addr 0
        # or { "cmd": "is 1" }          input HDMI-2
        try:
            cmd = payload.get('cmd', '')
            ok, msg = apply_cec_command(cmd)
        except (TypeError, ValueError, OverflowError) as exc:
            return {'action': action, 'display_index': display_index, 'ok': False, 'code': 'invalid_payload', 'message': str(exc), 'started_at': started}
        details = {}
        if ok and isinstance(cmd, str) and (cmd.startswith('pow ') or cmd.startswith('standby ')):
            render_state = 'on' if cmd.startswith('pow ') else 'off'
            render_ok, render_message, render_details = sync_display_renderer_power_state(display_index, render_state)
            details.update(render_details)
            details['render_state'] = render_state
            if ok and _WATCHDOG is not None and display_index is not None:
                try:
                    _WATCHDOG.record_display_power_intent(
                        Path(ctx['cache_dir']), display_index,
                        'sleep' if render_state == 'off' else 'on',
                        'cec_send',
                    )
                except Exception:
                    pass
            if not render_ok:
                return {
                    'action': action, 'display_index': display_index, 'ok': False,
                    'partial': True, 'message': f'{msg}; renderer transition failed: {render_message}',
                    'details': details, 'started_at': started,
                }
            msg = f'{msg}; {render_message}'
        return {'action': action, 'display_index': display_index, 'ok': ok, 'message': msg, 'details': details, 'started_at': started}

    if action == 'ir_send':
        # IR control — stub; hardware integration for later
        return {'action': action, 'display_index': display_index, 'ok': False,
                'message': 'IR control not yet implemented. Set method to DDC or CEC.',
                'started_at': started}

    return {'action': action, 'display_index': display_index, 'ok': False,
            'code': 'unsupported_action', 'execution_enabled': False,
            'message': f'unknown action: {action}', 'started_at': started}


def _watchdog_adopted(server: str | None) -> bool:
    try:
        _shared_current_server_url(server)
        return True
    except ValueError:
        return False


def run_watchdog_tick(ctx: dict) -> dict | None:
    if _WATCHDOG is None:
        return None
    cache_dir = Path(ctx['cache_dir'])

    def recover(display_index: int):
        result = execute('restart_renderer', {'display_index': display_index}, ctx)
        return bool(result.get('ok')), str(result.get('message') or '')

    def preview_alive(display_index: int) -> bool:
        return _preview_process_alive(_preview_pid_path(cache_dir, display_index))

    def power_state(connector: str):
        return current_display_power_state(connector, _preview_wayland_env())

    return _WATCHDOG.run_watchdog_tick(
        cache_dir,
        adopted=_watchdog_adopted(ctx.get('server')),
        recover_fn=recover,
        power_state_fn=power_state,
        preview_alive_fn=preview_alive,
    )


def _watchdog_loop(ctx: dict, stop_event: threading.Event) -> None:
    interval = getattr(_WATCHDOG, 'WATCHDOG_INTERVAL_SECONDS', 60) if _WATCHDOG is not None else 60
    while not stop_event.is_set():
        try:
            ctx['server'] = _shared_current_server_url(ctx.get('server'))
        except ValueError:
            stop_event.wait(1.0)
            continue
        try:
            run_watchdog_tick(ctx)
        except Exception as exc:
            print(f'watchdog tick failed: {exc}', flush=True)
        stop_event.wait(interval)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument('--pending-file', default=os.environ.get('RIPLEY_PENDING_FILE'))
    ap.add_argument('--result-file', default=os.environ.get('RIPLEY_RESULT_FILE'))
    ap.add_argument('--server', default=os.environ.get('RIPLEY_SERVER_URL'))
    ap.add_argument('--client-id', default=os.environ.get('RIPLEY_CLIENT_ID'))
    ap.add_argument('--cache-dir', default=os.environ.get('RIPLEY_CLIENT_CACHE_DIR', os.path.expanduser('~/.local/share/ripley-player-client/cache')))
    ap.add_argument('--watch', action='store_true', help='Loop, processing new pending files as they appear')
    ap.add_argument('--watch-interval', type=float, default=2.0)
    ap.add_argument('--preview-loop', action='store_true', help=argparse.SUPPRESS)
    ap.add_argument('--display-index', type=int)
    ap.add_argument('--preview-interval', type=int, default=5)
    ap.add_argument('--preview-duration', type=int, default=120)
    args = ap.parse_args()

    try:
        args.server = _shared_current_server_url(args.server)
    except ValueError as exc:
        if args.watch:
            print('actor waiting for adoption: no server URL configured yet', flush=True)
            while True:
                time.sleep(1.0)
                try:
                    args.server = _shared_current_server_url(args.server)
                    print(f'actor server URL is now configured: {args.server}', flush=True)
                    break
                except ValueError:
                    continue
        else:
            ap.error(str(exc))

    if args.preview_loop:
        if not args.client_id or not args.cache_dir or args.display_index is None:
            ap.error('--preview-loop requires --client-id, --cache-dir, and --display-index')
        return run_preview_loop(
            args.server, args.client_id, Path(args.cache_dir), args.display_index,
            max(2, min(args.preview_interval, 30)), max(10, min(args.preview_duration, 300)),
        )

    if not args.pending_file:
        ap.error('--pending-file (or RIPLEY_PENDING_FILE) is required')

    pending_path = Path(args.pending_file)
    result_path = Path(args.result_file) if args.result_file else pending_path.with_name('command-result.json')
    _ensure_real_directory(result_path.parent, create=True)

    ctx = {
        'server': args.server,
        'client_id': args.client_id or '',
        'cache_dir': args.cache_dir,
    }

    def process_one():
        try:
            ctx['server'] = _shared_current_server_url(ctx['server'])
        except ValueError:
            pass
        if not pending_path.exists():
            return False
        try:
            spec = _parse_pending_command(
                _read_bounded_text(pending_path, MAX_PENDING_BYTES)
            )
        except Exception as e:
            result = {'action': 'unknown', 'ok': False, 'message': f'bad pending file: {e}', 'started_at': datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None).isoformat() + 'Z'}
            _atomic_write_text(result_path, json.dumps(result, indent=2))
            try: pending_path.unlink()
            except Exception: pass
            return True
        try:
            validate_pending_command(spec, ctx['client_id'])
        except Exception as e:
            action = spec.get('action', 'unknown') if isinstance(spec, dict) else 'unknown'
            result = {
                'action': action, 'ok': False, 'code': 'invalid_command',
                'execution_enabled': False, 'message': str(e),
                'started_at': datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None).isoformat() + 'Z',
                'client_id': ctx['client_id'] or None,
                'requested_at': spec.get('requested_at') if isinstance(spec, dict) else None,
            }
            if isinstance(spec, dict) and spec.get('command_id'):
                result['command_id'] = spec.get('command_id')
            _atomic_write_text(result_path, json.dumps(result, indent=2))
            try: pending_path.unlink()
            except Exception: pass
            return True
        action = spec.get('action', 'unknown')
        ctx['command_id'] = spec.get('command_id')
        result = execute(action, spec.get('payload'), ctx)
        result['finished_at'] = datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None).isoformat() + 'Z'
        result['client_id'] = ctx['client_id'] or None
        result['requested_at'] = spec.get('requested_at')
        if spec.get('command_id'):
            result['command_id'] = spec.get('command_id')
        _atomic_write_text(result_path, json.dumps(result, indent=2))
        try: pending_path.unlink()
        except Exception: pass
        print(f'actor: {action} -> ok={result["ok"]} {result["message"]}', flush=True)
        return True

    if args.watch:
        stop_event = threading.Event()
        watchdog_thread = None
        if _WATCHDOG is not None:
            watchdog_thread = threading.Thread(
                target=_watchdog_loop, args=(ctx, stop_event),
                name='screentra-watchdog', daemon=True,
            )
            watchdog_thread.start()
        try:
            while True:
                if process_one():
                    continue
                time.sleep(args.watch_interval)
        finally:
            stop_event.set()
    else:
        processed = process_one()
        return 0 if processed else 0


if __name__ == '__main__':
    raise SystemExit(main())
