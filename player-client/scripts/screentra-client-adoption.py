#!/usr/bin/env python3
"""Screentra Cast client unadopted-state and adoption-code manager.

While the player has no server URL, this helper keeps a rotating 6-digit
adoption code on disk so the local renderer can show it. Network
announcements and the TCP adoption listener belong to a later change.
"""
from __future__ import annotations

import argparse
import json
import os
import secrets
import stat
import sys
import tempfile
import time
from pathlib import Path

CODE_TTL_SECONDS = 900
MAX_FAILED_ATTEMPTS = 5
STATE_FILENAME = 'adoption-state.json'
SERVER_FILENAME = 'server'
SERVERS_JSON_FILENAME = 'servers.json'
STATE_MODE = 0o600
MAX_STATE_BYTES = 4096
MAX_SERVER_FILE_BYTES = 4096
DEFAULT_POLL_SECONDS = 2.0
ADOPTED_IDLE_POLL_SECONDS = 15.0


def client_install_dir(install_dir=None) -> Path:
    if install_dir is not None:
        return Path(install_dir)
    env = os.environ.get('RIPLEY_CLIENT_DIR', '').strip()
    if env:
        return Path(env)
    return Path.home() / '.local/share/screentra-client'


def adoption_state_path(install_dir=None) -> Path:
    return client_install_dir(install_dir) / STATE_FILENAME


def server_file_path(install_dir=None) -> Path:
    return client_install_dir(install_dir) / SERVER_FILENAME


def servers_json_path(install_dir=None) -> Path:
    return client_install_dir(install_dir) / SERVERS_JSON_FILENAME


def generate_adoption_code() -> str:
    """Return a cryptographically random 6-digit code, unrelated to client_id."""
    return f'{secrets.randbelow(1_000_000):06d}'


def _reject_symlink(path: Path) -> None:
    try:
        metadata = os.lstat(path)
    except FileNotFoundError:
        return
    if stat.S_ISLNK(metadata.st_mode):
        raise ValueError(f'refusing to follow symlink: {path}')


def _read_bounded_text(path: Path, maximum: int) -> str:
    _reject_symlink(path)
    flags = os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0)
    descriptor = os.open(os.fspath(path), flags)
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > maximum:
            raise ValueError('adoption file is not a bounded regular file')
        raw = os.read(descriptor, maximum + 1)
    finally:
        os.close(descriptor)
    if len(raw) > maximum:
        raise ValueError('adoption file exceeds its bound')
    return raw.decode('utf-8')


def _atomic_write_state(path: Path, payload: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(payload, indent=2, sort_keys=True) + '\n'
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=f'.{path.name}.', suffix='.tmp', dir=str(path.parent)
    )
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, 'w', encoding='utf-8') as handle:
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(temporary, STATE_MODE)
        os.replace(temporary, path)
        os.chmod(path, STATE_MODE)
        temporary = None
    finally:
        if temporary is not None:
            try:
                temporary.unlink()
            except FileNotFoundError:
                pass


def _valid_code(value) -> bool:
    return isinstance(value, str) and len(value) == 6 and value.isdigit()


def _normalize_state(raw) -> dict | None:
    if not isinstance(raw, dict):
        return None
    code = raw.get('code')
    expires_at = raw.get('expires_at')
    attempts = raw.get('attempts', 0)
    if not _valid_code(code):
        return None
    try:
        expires_at = float(expires_at)
        attempts = int(attempts)
    except (TypeError, ValueError):
        return None
    if attempts < 0:
        attempts = 0
    return {'code': code, 'expires_at': expires_at, 'attempts': attempts}


def load_adoption_state(install_dir=None) -> dict | None:
    path = adoption_state_path(install_dir)
    try:
        raw = json.loads(_read_bounded_text(path, MAX_STATE_BYTES))
    except (OSError, UnicodeError, ValueError, json.JSONDecodeError):
        return None
    return _normalize_state(raw)


def save_adoption_state(state: dict, install_dir=None) -> dict:
    normalized = _normalize_state(state)
    if normalized is None:
        raise ValueError('adoption state is invalid')
    _atomic_write_state(adoption_state_path(install_dir), normalized)
    return normalized


def clear_adoption_state(install_dir=None) -> bool:
    """Remove leftover adoption state after the client is adopted."""
    path = adoption_state_path(install_dir)
    try:
        _reject_symlink(path)
        path.unlink()
        return True
    except FileNotFoundError:
        return False
    except OSError:
        return False


def _server_file_has_url(path: Path) -> bool:
    try:
        value = _read_bounded_text(path, MAX_SERVER_FILE_BYTES).strip()
    except (OSError, UnicodeError, ValueError):
        return False
    return bool(value)


def _servers_json_has_url(path: Path) -> bool:
    try:
        payload = json.loads(_read_bounded_text(path, MAX_STATE_BYTES * 16))
    except (OSError, UnicodeError, ValueError, json.JSONDecodeError):
        return False
    if isinstance(payload, dict):
        raw = payload.get('servers')
    else:
        raw = payload
    if not isinstance(raw, list):
        return False
    return any(isinstance(item, str) and item.strip() for item in raw)


def is_adopted(install_dir=None) -> bool:
    """True when a server URL file is present (normal / already adopted install)."""
    return _server_file_has_url(server_file_path(install_dir)) or _servers_json_has_url(
        servers_json_path(install_dir)
    )


def is_unadopted(install_dir=None) -> bool:
    return not is_adopted(install_dir)


def _expired(state: dict, now: float) -> bool:
    return now >= float(state['expires_at'])


def rotate_adoption_code(install_dir=None, now=None) -> dict:
    """Issue a fresh code, reset attempts, and persist it with 0600 permissions."""
    now = time.time() if now is None else float(now)
    state = {
        'code': generate_adoption_code(),
        'expires_at': now + CODE_TTL_SECONDS,
        'attempts': 0,
    }
    return save_adoption_state(state, install_dir)


def ensure_adoption_code(install_dir=None, now=None) -> dict | None:
    """Return the current unadopted code, rotating it when missing or expired.

    When the client is already adopted, leftover state is cleared and None is
    returned so callers can stay idle.
    """
    now = time.time() if now is None else float(now)
    if is_adopted(install_dir):
        clear_adoption_state(install_dir)
        return None
    state = load_adoption_state(install_dir)
    if state is None or _expired(state, now) or state['attempts'] >= MAX_FAILED_ATTEMPTS:
        return rotate_adoption_code(install_dir, now=now)
    return state


def current_adoption_code(install_dir=None, now=None) -> str | None:
    state = ensure_adoption_code(install_dir, now=now)
    if not state:
        return None
    return state['code']


def record_failed_attempt(install_dir=None, now=None) -> dict | None:
    """Count a failed adoption attempt and rotate the code after five failures.

    Ready for the later network listener; this helper does not open sockets.
    """
    now = time.time() if now is None else float(now)
    if is_adopted(install_dir):
        clear_adoption_state(install_dir)
        return None
    state = ensure_adoption_code(install_dir, now=now)
    if state is None:
        return None
    attempts = int(state['attempts']) + 1
    if attempts >= MAX_FAILED_ATTEMPTS:
        return rotate_adoption_code(install_dir, now=now)
    state['attempts'] = attempts
    return save_adoption_state(state, install_dir)


def mark_adopted(install_dir=None) -> None:
    """Clear adoption state after a successful adoption writes the server file."""
    clear_adoption_state(install_dir)


def run_once(install_dir=None, now=None) -> dict | None:
    return ensure_adoption_code(install_dir, now=now)


def run_loop(install_dir=None, poll_seconds=DEFAULT_POLL_SECONDS, once=False) -> int:
    install_dir = client_install_dir(install_dir)
    poll_seconds = max(0.2, float(poll_seconds))
    while True:
        if is_adopted(install_dir):
            clear_adoption_state(install_dir)
            if once:
                return 0
            time.sleep(max(poll_seconds, ADOPTED_IDLE_POLL_SECONDS))
            continue
        ensure_adoption_code(install_dir)
        if once:
            return 0
        time.sleep(poll_seconds)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description='Manage the unadopted client adoption code')
    parser.add_argument('--install-dir', default=None)
    parser.add_argument('--once', action='store_true')
    parser.add_argument('--poll-seconds', type=float, default=DEFAULT_POLL_SECONDS)
    parser.add_argument('--print-code', action='store_true')
    args = parser.parse_args(argv)
    install_dir = client_install_dir(args.install_dir)
    if args.print_code:
        code = current_adoption_code(install_dir)
        if code:
            print(code)
            return 0
        return 1
    return run_loop(install_dir, poll_seconds=args.poll_seconds, once=args.once)


if __name__ == '__main__':
    raise SystemExit(main())
