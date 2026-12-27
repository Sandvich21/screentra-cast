#!/usr/bin/env python3
"""Root-verified player updater with last-known-good backup and auto-rollback."""
from __future__ import annotations

import hashlib
import json
import os
import pathlib
import re
import shutil
import ssl
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request

MAX_MANIFEST = 64 * 1024
MAX_INSTALLER = 16 * 1024 * 1024
MAX_SIGNATURE = 16 * 1024
MAX_BACKUP_BYTES = 64 * 1024 * 1024
MAX_BACKUP_FILES = 4000
DEFAULT_VERIFY_SECONDS = 600
EXPECTED_ARTIFACT_PATH = '/install/player-client.sh'
EXPECTED_SIGNATURE_PATH = '/install/player-client.sh.sig'
VERSION_RE = re.compile(r'[A-Za-z0-9._+-]{1,64}')
PROTECTED_NAMES = {
    'client-id',
    'client-auth-token',
    'server',
    'servers.json',
    'screentra-cast-signage-ca.crt',
    'config.json',
    'admin-auth',
    'cache',
    'media-cache',
    'backups',
}
PROTECTED_SUFFIXES = ('.crt', '.key', '.pem', '.p12', '.pfx')
PLAYER_FILE_SUFFIXES = ('.py', '.sh', '.html', '.service', '.path', '.timer')
PLAYER_FILE_NAMES = {'VERSION', 'os-info'}
LIBEXEC_NAMES = (
    'screentra-cast-client-updater.py',
    'screentra-cast-kiosk-control',
)
SYSTEM_UNIT_NAMES = (
    'screentra-cast-kiosk@.service',
    'screentra-client-updater.service',
    'screentra-client-updater.path',
    'screentra-client-update-verify.service',
    'screentra-client-update-verify.timer',
)
PLAYER_SERVICES = (
    'screentra-client-heartbeat.service',
    'screentra-client-actor.service',
    'screentra-client-renderer@.service',
    'screentra-kiosk-browser@.service',
)


def rooted(path: str) -> pathlib.Path:
    root = os.environ.get('SCREENTRA_UPDATE_ROOT', '').rstrip('/')
    if root:
        return pathlib.Path(root + path)
    return pathlib.Path(path)


def env_path(name: str, default: str) -> pathlib.Path:
    value = os.environ.get(name, '').strip()
    if value:
        return pathlib.Path(value)
    return rooted(default)


class Layout:
    def __init__(self) -> None:
        self.update_dir = env_path('UPDATE_DIR', '/var/lib/screentra-cast/update')
        self.install_dir = env_path('INSTALL_DIR', '/home/board/.local/share/screentra-client')
        self.libexec_dir = env_path('LIBEXEC_DIR', '/usr/local/libexec')
        self.bin_dir = env_path('BIN_DIR', '/home/board/.local/bin')
        self.usr_bin_dir = env_path('USR_BIN_DIR', '/usr/local/bin')
        self.systemd_dir = env_path('SYSTEMD_DIR', '/etc/systemd/system')
        self.systemd_user_dir = env_path(
            'SYSTEMD_USER_DIR', '/home/board/.config/systemd/user'
        )
        self.digest_file = env_path('DIGEST_FILE', '/etc/screentra-cast/client-update.sha256')
        self.request_file = env_path('REQUEST_FILE', str(self.update_dir / 'request'))
        self.result_file = env_path('RESULT_FILE', str(self.update_dir / 'result.json'))
        self.previous_dir = self.update_dir / 'previous'
        self.pending_file = self.update_dir / 'pending.json'
        self.guard_file = self.update_dir / 'rollback-guard.json'
        self.heartbeat_ok_file = self.install_dir / 'cache' / 'update-heartbeat-ok.json'
        self.server = os.environ.get('SERVER_URL', '').rstrip('/')
        self.client_id = os.environ.get('CLIENT_ID', '')
        self.ca_file = env_path('CA_FILE', str(self.install_dir / 'screentra-cast-signage-ca.crt'))
        self.auth_token_file = env_path(
            'AUTH_TOKEN_FILE', str(self.install_dir / 'client-auth-token')
        )
        self.public_key_file = env_path(
            'PUBLIC_KEY_FILE', '/etc/screentra-cast/client-update-signing.pub'
        )

    def verify_seconds(self) -> int:
        raw = os.environ.get('VERIFY_SECONDS') or os.environ.get(
            'SCREENTRA_UPDATE_VERIFY_SECONDS', ''
        )
        try:
            value = int(str(raw).strip() or DEFAULT_VERIFY_SECONDS)
        except ValueError:
            value = DEFAULT_VERIFY_SECONDS
        return max(30, min(value, 3600))

    def skip_systemd(self) -> bool:
        return os.environ.get('SCREENTRA_UPDATE_SKIP_SYSTEMD', '') in ('1', 'true', 'yes')

    def now(self) -> float:
        raw = os.environ.get('SCREENTRA_UPDATE_NOW', '').strip()
        if raw:
            try:
                return float(raw)
            except ValueError:
                pass
        return time.time()


def same_origin(server: str, candidate: str) -> bool:
    base = urllib.parse.urlparse(server)
    parsed = urllib.parse.urlparse(candidate)
    return (parsed.scheme, parsed.hostname, parsed.port or (443 if parsed.scheme == 'https' else 80)) == (
        base.scheme, base.hostname, base.port or (443 if base.scheme == 'https' else 80)
    )


def bounded_read(response, limit: int) -> bytes:
    data = response.read(limit + 1)
    if len(data) > limit:
        raise RuntimeError('update response exceeded its size limit')
    return data


def bounded_read_text(path: pathlib.Path, limit: int, encoding: str = 'utf-8') -> str:
    with path.open('rb') as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise RuntimeError('local update file exceeded its size limit')
    return data.decode(encoding)


def bounded_read_file(path: pathlib.Path, limit: int) -> bytes:
    with path.open('rb') as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise RuntimeError('local update file exceeded its size limit')
    return data


def write_json(path: pathlib.Path, payload: dict, mode: int = 0o660) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(f'.{path.name}.tmp')
    temporary.write_text(json.dumps(payload, separators=(',', ':'))[:8192] + '\n', encoding='utf-8')
    temporary.chmod(mode)
    os.replace(temporary, path)


def read_json(path: pathlib.Path, limit: int = 8192) -> dict | None:
    if not path.is_file():
        return None
    try:
        data = json.loads(bounded_read_text(path, limit))
    except Exception:
        return None
    return data if isinstance(data, dict) else None


def write_result(result_file: pathlib.Path, result: dict) -> None:
    write_json(result_file, result, 0o660)


def iso_now(now: float) -> str:
    return time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime(now))


def current_version(install_dir: pathlib.Path) -> str:
    version_file = install_dir / 'VERSION'
    if not version_file.is_file():
        return ''
    value = bounded_read_text(version_file, 128, 'ascii').strip()
    return value if VERSION_RE.fullmatch(value) else ''


def is_protected(path: pathlib.Path, install_dir: pathlib.Path) -> bool:
    try:
        relative = path.relative_to(install_dir)
    except ValueError:
        return False
    parts = relative.parts
    if not parts:
        return True
    if parts[0] in PROTECTED_NAMES:
        return True
    name = path.name
    if name in PROTECTED_NAMES:
        return True
    if name.endswith(PROTECTED_SUFFIXES):
        return True
    if name.startswith('chromium-profile'):
        return True
    return False


def should_backup_player_file(path: pathlib.Path) -> bool:
    if path.name in PLAYER_FILE_NAMES:
        return True
    return path.suffix in PLAYER_FILE_SUFFIXES or path.name.startswith('screentra-')


def copy_file(src: pathlib.Path, dest: pathlib.Path) -> int:
    dest.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(src, dest, follow_symlinks=False)
    return dest.stat().st_size


def ensure_media_cache(layout: Layout) -> None:
    cache = layout.install_dir / 'media-cache'
    cache.mkdir(parents=True, exist_ok=True)
    try:
        os.chmod(cache, 0o755)
    except OSError:
        pass


def snapshot_previous(layout: Layout) -> dict:
    """Copy last-known-good player files. Never copies identity, tokens, or CA."""
    staging = layout.update_dir / '.previous-staging'
    if staging.exists():
        shutil.rmtree(staging)
    staging.mkdir(parents=True, exist_ok=True)
    copied = 0
    total = 0
    manifest = {'files': [], 'from_version': current_version(layout.install_dir)}

    def take(src: pathlib.Path, dest: pathlib.Path) -> None:
        nonlocal copied, total
        if not src.is_file() or src.is_symlink():
            return
        size = src.stat().st_size
        if copied >= MAX_BACKUP_FILES or total + size > MAX_BACKUP_BYTES:
            raise RuntimeError('player backup exceeded its size limit')
        total += copy_file(src, dest)
        copied += 1
        manifest['files'].append(str(dest.relative_to(staging)))

    if layout.install_dir.is_dir():
        for dirpath, dirnames, filenames in os.walk(layout.install_dir, followlinks=False):
            current = pathlib.Path(dirpath)
            dirnames[:] = [
                name for name in dirnames
                if name not in PROTECTED_NAMES and not name.startswith('chromium-profile')
            ]
            if is_protected(current, layout.install_dir) and current != layout.install_dir:
                dirnames[:] = []
                continue
            for filename in filenames:
                src = current / filename
                if is_protected(src, layout.install_dir) or not should_backup_player_file(src):
                    continue
                take(src, staging / 'install' / src.relative_to(layout.install_dir))

    for name in LIBEXEC_NAMES:
        take(layout.libexec_dir / name, staging / 'libexec' / name)
    for name in SYSTEM_UNIT_NAMES:
        take(layout.systemd_dir / name, staging / 'systemd' / name)
    if layout.systemd_user_dir.is_dir():
        for src in sorted(layout.systemd_user_dir.glob('screentra-*')):
            if src.is_file() and not src.is_symlink():
                take(src, staging / 'systemd-user' / src.name)
    take(layout.bin_dir / 'screentra-client-status', staging / 'bin' / 'screentra-client-status')
    take(layout.usr_bin_dir / 'screentra-kiosk.sh', staging / 'usr-bin' / 'screentra-kiosk.sh')
    take(layout.digest_file, staging / 'digest' / 'client-update.sha256')

    write_json(staging / 'manifest.json', manifest, 0o600)
    if layout.previous_dir.exists():
        shutil.rmtree(layout.previous_dir)
    os.replace(staging, layout.previous_dir)
    return manifest


def restore_previous(layout: Layout) -> None:
    previous = layout.previous_dir
    if not previous.is_dir():
        raise RuntimeError('previous player backup is missing')
    install_src = previous / 'install'
    if install_src.is_dir():
        for dirpath, dirnames, filenames in os.walk(install_src, followlinks=False):
            current = pathlib.Path(dirpath)
            dirnames[:] = [name for name in dirnames if name not in PROTECTED_NAMES]
            for filename in filenames:
                src = current / filename
                dest = layout.install_dir / src.relative_to(install_src)
                if is_protected(dest, layout.install_dir):
                    continue
                dest.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(src, dest, follow_symlinks=False)
        # Remove player files that the failed installer added and that were not
        # in the last-known-good snapshot.
        kept = {
            pathlib.Path(item).relative_to('install')
            for item in (read_json(previous / 'manifest.json') or {}).get('files', [])
            if str(item).startswith('install/')
        }
        if layout.install_dir.is_dir():
            for dirpath, dirnames, filenames in os.walk(layout.install_dir, followlinks=False):
                current = pathlib.Path(dirpath)
                dirnames[:] = [
                    name for name in dirnames
                    if name not in PROTECTED_NAMES and not name.startswith('chromium-profile')
                ]
                for filename in filenames:
                    dest = current / filename
                    if is_protected(dest, layout.install_dir) or not should_backup_player_file(dest):
                        continue
                    relative = dest.relative_to(layout.install_dir)
                    if relative not in kept:
                        dest.unlink(missing_ok=True)

    def restore_named(src_dir: pathlib.Path, dest_dir: pathlib.Path, names: tuple[str, ...] | None = None) -> None:
        if not src_dir.is_dir():
            return
        dest_dir.mkdir(parents=True, exist_ok=True)
        entries = [src_dir / name for name in names] if names else list(src_dir.iterdir())
        for src in entries:
            if src.is_file() and not src.is_symlink():
                shutil.copy2(src, dest_dir / src.name, follow_symlinks=False)

    restore_named(previous / 'libexec', layout.libexec_dir, LIBEXEC_NAMES)
    restore_named(previous / 'systemd', layout.systemd_dir, SYSTEM_UNIT_NAMES)
    restore_named(previous / 'systemd-user', layout.systemd_user_dir)
    restore_named(previous / 'bin', layout.bin_dir)
    restore_named(previous / 'usr-bin', layout.usr_bin_dir)
    digest_src = previous / 'digest' / 'client-update.sha256'
    if digest_src.is_file():
        layout.digest_file.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(digest_src, layout.digest_file, follow_symlinks=False)


def restart_player_services(layout: Layout) -> None:
    if layout.skip_systemd():
        return
    subprocess.run(['systemctl', 'daemon-reload'], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=30)
    user = os.environ.get('SCREENTRA_BOARD_USER', 'board')
    for unit in PLAYER_SERVICES:
        subprocess.run(
            ['systemctl', '--user', '-M', f'{user}@', 'restart', unit],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=30,
        )
    subprocess.run(
        ['systemctl', 'restart', 'screentra-cast-kiosk@0.service'],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=30,
    )


def arm_verify_timer(layout: Layout) -> None:
    if layout.skip_systemd():
        return
    subprocess.run(
        ['systemctl', 'enable', '--now', 'screentra-client-update-verify.timer'],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=30,
    )


def disarm_verify_timer(layout: Layout) -> None:
    if layout.skip_systemd():
        return
    subprocess.run(
        ['systemctl', 'disable', '--now', 'screentra-client-update-verify.timer'],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=30,
    )


def heartbeat_verified(layout: Layout, pending: dict) -> bool:
    marker = read_json(layout.heartbeat_ok_file)
    if not marker:
        return False
    version = str(marker.get('version') or '').strip()
    attempted = str(pending.get('attempted_version') or '').strip()
    if attempted and version != attempted:
        return False
    try:
        registered_at = float(marker.get('registered_at') or 0)
        started_at = float(pending.get('started_at_epoch') or 0)
    except (TypeError, ValueError):
        return False
    return registered_at + 1 >= started_at


def result_payload(
    *,
    ok: bool,
    now: float,
    from_version: str,
    attempted_version: str,
    reason: str | None = None,
    rolled_back: bool = False,
    verified: bool = False,
    command_id: str | None = None,
    extra: dict | None = None,
) -> dict:
    payload = {
        'ok': ok,
        'updated': True,
        'verified': verified,
        'rolled_back': rolled_back,
        'from_version': from_version,
        'attempted_version': attempted_version,
        'finished_at': iso_now(now),
        'updated_at': now,
    }
    if reason:
        payload['reason'] = reason[:400]
        payload['error'] = reason[:400]
    if command_id:
        payload['command_id'] = command_id
    if extra:
        payload.update(extra)
    return payload


def rollback(layout: Layout, pending: dict, reason: str) -> dict:
    guard = read_json(layout.guard_file) or {}
    now = layout.now()
    from_version = str(pending.get('from_version') or '')
    attempted = str(pending.get('attempted_version') or '')
    command_id = pending.get('command_id') if isinstance(pending.get('command_id'), str) else None
    if guard.get('active'):
        result = result_payload(
            ok=False,
            now=now,
            from_version=from_version,
            attempted_version=attempted,
            reason='restored version is also unhealthy; refusing a second rollback',
            rolled_back=True,
            command_id=command_id,
            extra={'loop_guard': True, 'started_at': pending.get('started_at')},
        )
        write_result(layout.result_file, result)
        layout.pending_file.unlink(missing_ok=True)
        disarm_verify_timer(layout)
        return result
    restore_previous(layout)
    restart_player_services(layout)
    write_json(
        layout.guard_file,
        {
            'active': True,
            'from_version': from_version,
            'attempted_version': attempted,
            'restored_version': current_version(layout.install_dir),
            'reason': reason[:400],
            'rolled_back_at': iso_now(now),
        },
        0o600,
    )
    result = result_payload(
        ok=False,
        now=now,
        from_version=from_version,
        attempted_version=attempted,
        reason=reason,
        rolled_back=True,
        command_id=command_id,
        extra={'started_at': pending.get('started_at'), 'rolled_back_at': iso_now(now)},
    )
    write_result(layout.result_file, result)
    layout.pending_file.unlink(missing_ok=True)
    layout.heartbeat_ok_file.unlink(missing_ok=True)
    # Keep a short post-rollback watch so an unhealthy restored version is recorded
    # without flipping back to the failed update.
    write_json(
        layout.pending_file,
        {
            'phase': 'post-rollback',
            'from_version': from_version,
            'attempted_version': attempted,
            'restored_version': current_version(layout.install_dir),
            'started_at': iso_now(now),
            'started_at_epoch': now,
            'deadline_epoch': now + layout.verify_seconds(),
            'command_id': command_id,
        },
        0o600,
    )
    arm_verify_timer(layout)
    return result


def finish_success(layout: Layout, pending: dict) -> dict:
    now = layout.now()
    command_id = pending.get('command_id') if isinstance(pending.get('command_id'), str) else None
    result = result_payload(
        ok=True,
        now=now,
        from_version=str(pending.get('from_version') or ''),
        attempted_version=str(pending.get('attempted_version') or ''),
        verified=True,
        command_id=command_id,
        extra={
            'sha256': pending.get('sha256'),
            'started_at': pending.get('started_at'),
            'verified_at': iso_now(now),
        },
    )
    write_result(layout.result_file, result)
    layout.pending_file.unlink(missing_ok=True)
    layout.guard_file.unlink(missing_ok=True)
    disarm_verify_timer(layout)
    return result


def verify_pending(layout: Layout | None = None) -> int:
    layout = layout or Layout()
    pending = read_json(layout.pending_file)
    if not pending:
        disarm_verify_timer(layout)
        return 0
    now = layout.now()
    phase = str(pending.get('phase') or 'verify')
    if phase == 'post-rollback':
        restored = str(pending.get('restored_version') or pending.get('from_version') or '')
        marker = read_json(layout.heartbeat_ok_file) or {}
        healthy = str(marker.get('version') or '') == restored and float(marker.get('registered_at') or 0) + 1 >= float(pending.get('started_at_epoch') or 0)
        if healthy:
            layout.pending_file.unlink(missing_ok=True)
            disarm_verify_timer(layout)
            return 0
        try:
            deadline = float(pending.get('deadline_epoch') or 0)
        except (TypeError, ValueError):
            deadline = 0
        if now < deadline:
            return 0
        result = read_json(layout.result_file) or {}
        result.update({
            'ok': False,
            'rolled_back': True,
            'restored_healthy': False,
            'reason': 'restored version did not register after rollback',
            'finished_at': iso_now(now),
        })
        write_result(layout.result_file, result)
        layout.pending_file.unlink(missing_ok=True)
        disarm_verify_timer(layout)
        return 1
    if heartbeat_verified(layout, pending):
        finish_success(layout, pending)
        return 0
    try:
        deadline = float(pending.get('deadline_epoch') or 0)
    except (TypeError, ValueError):
        deadline = 0
    if now < deadline:
        return 0
    rollback(layout, pending, 'post-update heartbeat verification timed out')
    return 1


def allowed_artifact_path(path: str) -> bool:
    if path == EXPECTED_ARTIFACT_PATH:
        return True
    return bool(re.fullmatch(r'/install/releases/[A-Za-z0-9._-]{1,128}/player-client\.sh', path))


def allowed_signature_path(path: str) -> bool:
    if path == EXPECTED_SIGNATURE_PATH:
        return True
    return bool(re.fullmatch(r'/install/releases/[A-Za-z0-9._-]{1,128}/player-client\.sh\.sig', path))


def run_installer(layout: Layout, installer: pathlib.Path) -> None:
    runner = os.environ.get('SCREENTRA_UPDATE_INSTALLER_RUNNER', '').strip()
    environment = os.environ.copy()
    environment.update({
        'SCREENTRA_SERVER_URL': layout.server,
        'RIPLEY_CLIENT_ID': layout.client_id,
        'SCREENTRA_CLIENT_DIR': str(layout.install_dir),
    })
    command = [runner, str(installer)] if runner else ['/bin/bash', str(installer)]
    completed = subprocess.run(
        command,
        env=environment,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=300,
    )
    if completed.returncode != 0:
        raise RuntimeError('verified installer failed')


def apply_verified_installer(
    layout: Layout,
    installer: pathlib.Path,
    expected_sha: str,
    attempted_version: str,
    command_id: str | None,
) -> dict:
    pending_existing = read_json(layout.pending_file)
    if pending_existing and pending_existing.get('phase') != 'post-rollback':
        return verify_pending(layout) or read_json(layout.result_file) or pending_existing
    from_version = current_version(layout.install_dir)
    snapshot_previous(layout)
    ensure_media_cache(layout)
    now = layout.now()
    pending = {
        'phase': 'verify',
        'from_version': from_version,
        'attempted_version': attempted_version or current_version(layout.install_dir),
        'sha256': expected_sha,
        'started_at': iso_now(now),
        'started_at_epoch': now,
        'deadline_epoch': now + layout.verify_seconds(),
        'command_id': command_id,
    }
    write_json(layout.pending_file, pending, 0o600)
    layout.heartbeat_ok_file.unlink(missing_ok=True)
    try:
        run_installer(layout, installer)
    except Exception as exc:
        return rollback(layout, pending, str(exc)[:400] or 'verified installer failed')
    attempted = attempted_version or current_version(layout.install_dir)
    pending['attempted_version'] = attempted
    write_json(layout.pending_file, pending, 0o600)
    if layout.digest_file:
        layout.digest_file.parent.mkdir(parents=True, exist_ok=True)
        layout.digest_file.write_text(expected_sha + '\n', encoding='ascii')
        try:
            layout.digest_file.chmod(0o644)
        except OSError:
            pass
    write_result(
        layout.result_file,
        {
            'ok': True,
            'updated': True,
            'verified': False,
            'pending': True,
            'from_version': from_version,
            'attempted_version': attempted,
            'sha256': expected_sha,
            'started_at': pending['started_at'],
            'command_id': command_id,
        },
    )
    arm_verify_timer(layout)
    restart_player_services(layout)
    return pending


def parse_request_marker(layout: Layout) -> dict:
    if not layout.request_file.is_file():
        raise RuntimeError('update request marker is missing')
    marker = json.loads(bounded_read_text(layout.request_file, 4096))
    allowed = {'requested_at', 'client_id', 'reason', 'command_id'}
    if not isinstance(marker, dict) or set(marker) - allowed:
        raise RuntimeError('update request marker is invalid')
    command_id = marker.get('command_id')
    if command_id is not None and (
        not isinstance(command_id, str) or not command_id or len(command_id) > 128
    ):
        raise RuntimeError('update request marker is invalid')
    return marker


def download_and_verify(layout: Layout) -> tuple[pathlib.Path, pathlib.Path, str, str, tempfile.TemporaryDirectory]:
    if not layout.server.startswith('https://'):
        raise RuntimeError('remote update requires HTTPS')
    if not layout.ca_file.is_file() or not layout.public_key_file.is_file() or not layout.auth_token_file.is_file():
        raise RuntimeError('trusted update material is missing')
    token = bounded_read_text(layout.auth_token_file, 512).strip()
    if not token or len(token) > 512:
        raise RuntimeError('client token is invalid')
    current = bounded_read_text(layout.digest_file, 128, 'ascii').strip() if layout.digest_file.is_file() else ''
    if current and (len(current) != 64 or any(c not in '0123456789abcdef' for c in current.lower())):
        current = ''
    current_version_value = current_version(layout.install_dir)
    check_url = (
        layout.server
        + '/api/clients/'
        + urllib.parse.quote(layout.client_id, safe='')
        + '/update-check?current_sha256='
        + urllib.parse.quote(current, safe='')
        + (('&current_version=' + urllib.parse.quote(current_version_value, safe='')) if current_version_value else '')
    )
    context = ssl.create_default_context(cafile=str(layout.ca_file))
    headers = {'X-SCREENTRA-CLIENT-TOKEN': token, 'Accept': 'application/json'}
    request = urllib.request.Request(check_url, headers=headers)
    with urllib.request.urlopen(request, context=context, timeout=30) as response:
        manifest = json.loads(bounded_read(response, MAX_MANIFEST).decode('utf-8'))
    if not isinstance(manifest, dict) or not manifest.get('update_required'):
        return pathlib.Path(), pathlib.Path(), '', '', None  # type: ignore[return-value]
    artifact_url = urllib.parse.urljoin(layout.server + '/', str(manifest.get('artifact_url', '')))
    signature_url = urllib.parse.urljoin(layout.server + '/', str(manifest.get('signature_url', '')))
    artifact_path = urllib.parse.urlparse(artifact_url).path
    signature_path = urllib.parse.urlparse(signature_url).path
    if not same_origin(layout.server, artifact_url) or not allowed_artifact_path(artifact_path):
        raise RuntimeError('update artifact origin or path is invalid')
    if not same_origin(layout.server, signature_url) or not allowed_signature_path(signature_path):
        raise RuntimeError('update signature origin or path is invalid')
    expected_sha = str(manifest.get('sha256', '')).lower()
    if len(expected_sha) != 64 or any(c not in '0123456789abcdef' for c in expected_sha):
        raise RuntimeError('update digest is invalid')
    attempted_version = str(manifest.get('version') or '').strip()
    if attempted_version and not VERSION_RE.fullmatch(attempted_version):
        attempted_version = ''
    temp = tempfile.TemporaryDirectory(prefix='screentra-client-update-', dir=str(layout.update_dir))
    installer = pathlib.Path(temp.name) / 'player-client.sh'
    signature = pathlib.Path(temp.name) / 'player-client.sh.sig'
    with urllib.request.urlopen(urllib.request.Request(artifact_url, headers=headers), context=context, timeout=30) as response:
        installer.write_bytes(bounded_read(response, MAX_INSTALLER))
    with urllib.request.urlopen(urllib.request.Request(signature_url, headers=headers), context=context, timeout=30) as response:
        signature.write_bytes(bounded_read(response, MAX_SIGNATURE))
    actual_sha = hashlib.sha256(bounded_read_file(installer, MAX_INSTALLER)).hexdigest()
    if actual_sha != expected_sha:
        raise RuntimeError('update digest verification failed')
    verify = subprocess.run(
        ['openssl', 'pkeyutl', '-verify', '-rawin', '-pubin', '-inkey', str(layout.public_key_file), '-sigfile', str(signature), '-in', str(installer)],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=20,
    )
    if verify.returncode != 0:
        raise RuntimeError('update signature verification failed')
    installer.chmod(0o700)
    return installer, signature, expected_sha, attempted_version, temp


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    layout = Layout()
    layout.update_dir.mkdir(parents=True, exist_ok=True)
    if '--verify' in argv:
        return verify_pending(layout)
    pending = read_json(layout.pending_file)
    if pending and pending.get('phase') != 'post-rollback':
        return verify_pending(layout)
    marker = parse_request_marker(layout)
    command_id = marker.get('command_id') if isinstance(marker.get('command_id'), str) else None
    installer, _signature, expected_sha, attempted_version, temp = download_and_verify(layout)
    if temp is None:
        layout.request_file.unlink(missing_ok=True)
        write_result(layout.result_file, {'ok': True, 'updated': False, 'checked_at': layout.now()})
        return 0
    try:
        apply_verified_installer(layout, installer, expected_sha, attempted_version, command_id)
    finally:
        temp.cleanup()
    layout.request_file.unlink(missing_ok=True)
    return 0


if __name__ == '__main__':
    try:
        raise SystemExit(main())
    except Exception as exc:
        try:
            layout = Layout()
            pending = read_json(layout.pending_file)
            if pending and pending.get('phase') != 'post-rollback' and layout.previous_dir.is_dir():
                rollback(layout, pending, str(exc)[:400])
            else:
                write_result(layout.result_file, {'ok': False, 'error': str(exc)[:400], 'rolled_back': False})
        finally:
            raise SystemExit(1)
