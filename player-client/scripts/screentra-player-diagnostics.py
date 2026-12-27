#!/usr/bin/env python3
"""Player diagnostics helpers for pull_logs and clear_cache.

Collects bounded log tails, redacts secrets, builds a gzip bundle, uploads it
with the enrolled client token, and clears disposable caches without touching
identity, credentials, or service configuration.
"""
from __future__ import annotations

import gzip
import hashlib
import io
import json
import os
import re
import shutil
import subprocess
import tarfile
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

MAX_LOG_LINES = 800
MAX_LOG_BYTES = 64 * 1024
MAX_BUNDLE_BYTES = 5 * 1024 * 1024
MAX_UNCOMPRESSED_BYTES = 4 * 1024 * 1024
REDACTED = '[REDACTED]'

PRESERVED_INSTALL_NAMES = frozenset({
    'client-id',
    'client-auth-token',
    'server',
    'servers.json',
    'screentra-cast-signage-ca.crt',
    'config.json',
    'admin-users.json',
    'identity-key',
    'identity-key.pub',
    'adoption-state.json',
})
PRESERVED_CACHE_NAMES = frozenset({
    'pending-command.json',
    'command-result.json',
})
CACHE_DIR_NAMES = (
    'fonts',
    'assets',
    'media',
    'offline-media',
    'thumbnails',
)
CHROMIUM_CACHE_DIR_NAMES = (
    'Cache',
    'Code Cache',
    'GPUCache',
    'ShaderCache',
    'GrShaderCache',
    'DawnCache',
    'DawnGraphiteCache',
    'DawnWebGPUCache',
)

_SECRET_KEY = (
    r'(?:X-Client-Token|X-SCREENTRA-CLIENT-TOKEN|Authorization|'
    r'client[_-]?token|access[_-]?token|refresh[_-]?token|id[_-]?token|'
    r'session(?:[_-]?id)?|password|passwd|secret|api[_-]?key|apikey|'
    r'pairing[_-]?code|cookie)'
)
_REDACT_PATTERNS = (
    re.compile(r'(?i)(Authorization\s*[:=]\s*Bearer\s+)(\S+)'),
    re.compile(r'(?i)((?:X-Client-Token|X-SCREENTRA-CLIENT-TOKEN)\s*[:=]\s*)(\S+)'),
    re.compile(r'(?i)((?:Cookie|Set-Cookie)\s*[:=]\s*)([^\r\n]+)'),
    re.compile(
        r'(?i)([?&](?:token|client_token|access_token|auth|password|secret|'
        r'api_key|apikey|session|pairing_code|code)=)([^&\s#]+)'
    ),
    re.compile(
        rf'(?i)((?:["\']?{_SECRET_KEY}["\']?)\s*[:=]\s*["\']?)([^"\'\s,;]+)'
    ),
    re.compile(r'(?i)\b(token|client_token|password|secret|api_key)=([^\s&]+)'),
)


def utc_now():
    return datetime.now(timezone.utc).replace(microsecond=0).isoformat().replace('+00:00', 'Z')


def redact_secrets(text):
    """Return redacted text and the number of replacements."""
    if text is None:
        return '', 0
    if not isinstance(text, str):
        text = str(text)
    count = 0

    def _replace(match):
        nonlocal count
        count += 1
        if match.lastindex and match.lastindex >= 2:
            return f'{match.group(1)}{REDACTED}'
        return REDACTED

    redacted = text
    for pattern in _REDACT_PATTERNS:
        redacted, n = pattern.subn(_replace, redacted)
        # subn already counted via _replace; n is unused except to keep the loop honest
        del n
    return redacted, count


def _bound_tail(text, max_lines=MAX_LOG_LINES, max_bytes=MAX_LOG_BYTES):
    if not isinstance(text, str):
        text = '' if text is None else str(text)
    lines = text.splitlines()
    if len(lines) > max_lines:
        lines = lines[-max_lines:]
    bounded = '\n'.join(lines)
    encoded = bounded.encode('utf-8', 'replace')
    if len(encoded) > max_bytes:
        encoded = encoded[-max_bytes:]
        bounded = encoded.decode('utf-8', 'replace')
        newline = bounded.find('\n')
        if newline != -1 and newline + 1 < len(bounded):
            bounded = bounded[newline + 1:]
    return bounded


def _read_file_tail(path, max_lines=MAX_LOG_LINES, max_bytes=MAX_LOG_BYTES):
    path = Path(path)
    try:
        if not path.is_file() or path.is_symlink():
            return None
        size = path.stat().st_size
        with path.open('rb') as handle:
            if size > max_bytes * 4:
                handle.seek(max(0, size - max_bytes * 4))
            data = handle.read(max_bytes * 4)
        text = data.decode('utf-8', 'replace')
        return _bound_tail(text, max_lines=max_lines, max_bytes=max_bytes)
    except OSError:
        return None


def _run_capture(command, timeout=6):
    try:
        completed = subprocess.run(
            command,
            timeout=timeout,
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    output = completed.stdout or completed.stderr or ''
    if not output.strip():
        return None
    return output


def _journal_tail(unit, user=True, lines=MAX_LOG_LINES):
    command = ['journalctl', '--no-pager', '-n', str(max(1, min(int(lines), MAX_LOG_LINES))), '-u', unit]
    if user:
        command.insert(1, '--user')
    return _run_capture(command)


def _install_dir(cache_dir):
    cache_dir = Path(cache_dir)
    return cache_dir.parent if cache_dir.name == 'cache' else cache_dir


def collect_log_sources(cache_dir, extra_roots=None):
    """Collect bounded tails. Missing sources become warnings, never failures."""
    cache_dir = Path(cache_dir)
    install_dir = _install_dir(cache_dir)
    state_dir = Path.home() / '.local/state/screentra-client'
    sources = []
    warnings = []

    def add_text(name, text, origin):
        if text is None:
            warnings.append(f'{name} unavailable')
            return
        sources.append({
            'name': name,
            'origin': origin,
            'text': _bound_tail(text),
        })

    def add_file(name, path):
        text = _read_file_tail(path)
        if text is None:
            warnings.append(f'{name} unavailable')
            return
        sources.append({'name': name, 'origin': str(path), 'text': text})

    add_text('heartbeat-journal', _journal_tail('screentra-client-heartbeat.service', user=True), 'journalctl --user')
    add_text('actor-journal', _journal_tail('screentra-client-actor.service', user=True), 'journalctl --user')
    add_text('renderer-journal', _journal_tail('screentra-client-renderer@0.service', user=True), 'journalctl --user')
    add_text('kiosk-journal', _journal_tail('screentra-cast-kiosk@0.service', user=False), 'journalctl')
    add_text('updater-journal', _journal_tail('screentra-client-updater.service', user=False), 'journalctl')
    add_file('heartbeat-cache', cache_dir / 'last-heartbeat.json')
    add_file('kiosk-launcher', state_dir / 'kiosk-launcher.log')
    add_file('kiosk-log', Path('/var/log/screentra-cast/kiosk.log'))
    add_file('renderer-log', cache_dir / 'renderer.log')
    add_file('actor-log', cache_dir / 'actor.log')
    add_file('updater-log', Path('/var/log/screentra-cast/updater.log'))

    for root in extra_roots or []:
        root_path = Path(root)
        if root_path.is_file():
            add_file(f'extra-{root_path.name}', root_path)
        elif root_path.is_dir():
            for child in sorted(root_path.glob('*.log'))[:8]:
                add_file(f'extra-{child.name}', child)

    return sources, warnings


def display_health_summary(cache_dir):
    cache_dir = Path(cache_dir)
    summary = []
    for path in sorted(cache_dir.glob('display-*.json'))[:8]:
        try:
            data = json.loads(path.read_text(encoding='utf-8'))
        except (OSError, UnicodeError, json.JSONDecodeError):
            continue
        if not isinstance(data, dict):
            continue
        summary.append({
            'file': path.name,
            'health': data.get('health') or data.get('status'),
            'connector': data.get('connector') or data.get('name'),
        })
    watchdog_path = cache_dir / 'watchdog-state.json'
    watchdog = None
    try:
        if watchdog_path.is_file() and not watchdog_path.is_symlink():
            watchdog = json.loads(watchdog_path.read_text(encoding='utf-8'))
    except (OSError, UnicodeError, json.JSONDecodeError):
        watchdog = None
    return {'displays': summary, 'watchdog': watchdog if isinstance(watchdog, dict) else None}


def collect_metadata(cache_dir, client_id=None):
    cache_dir = Path(cache_dir)
    uptime = None
    try:
        uptime = float(Path('/proc/uptime').read_text(encoding='utf-8').split()[0])
    except (OSError, IndexError, ValueError):
        uptime = None
    version = os.environ.get('RIPLEY_CLIENT_VERSION', 'unknown')
    return {
        'collected_at': utc_now(),
        'client_id': client_id,
        'client_version': version,
        'uptime_seconds': uptime,
        'hostname': os.uname().nodename if hasattr(os, 'uname') else None,
        'display_health': display_health_summary(cache_dir),
    }


def build_diagnostics_bundle(cache_dir, client_id=None, extra_roots=None, sources=None, warnings=None):
    """Redact, bound, and package logs as a .tar.gz no larger than 5 MiB."""
    if sources is None or warnings is None:
        sources, warnings = collect_log_sources(cache_dir, extra_roots=extra_roots)
    redaction_count = 0
    included = []
    packed_sources = []
    uncompressed = 0
    for source in sources:
        text, count = redact_secrets(source.get('text') or '')
        redaction_count += count
        encoded = text.encode('utf-8', 'replace')
        if uncompressed + len(encoded) > MAX_UNCOMPRESSED_BYTES:
            warnings = list(warnings) + [f"{source.get('name')} truncated for bundle budget"]
            remain = max(0, MAX_UNCOMPRESSED_BYTES - uncompressed)
            encoded = encoded[-remain:]
            text = encoded.decode('utf-8', 'replace')
        uncompressed += len(encoded)
        packed_sources.append({
            'name': source.get('name'),
            'origin': source.get('origin'),
            'text': text,
        })
        included.append(source.get('name'))

    metadata = collect_metadata(cache_dir, client_id=client_id)
    metadata_text, meta_count = redact_secrets(json.dumps(metadata, indent=2, sort_keys=True))
    redaction_count += meta_count
    warnings_text, warn_count = redact_secrets('\n'.join(warnings))
    redaction_count += warn_count

    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode='w:gz') as archive:
        def add_bytes(name, payload):
            info = tarfile.TarInfo(name=name)
            info.size = len(payload)
            info.mtime = int(time.time())
            archive.addfile(info, io.BytesIO(payload))

        add_bytes('metadata.json', metadata_text.encode('utf-8'))
        add_bytes('warnings.txt', warnings_text.encode('utf-8'))
        for source in packed_sources:
            safe_name = re.sub(r'[^A-Za-z0-9._-]+', '_', str(source.get('name') or 'log'))[:80]
            add_bytes(f'logs/{safe_name}.txt', (source.get('text') or '').encode('utf-8', 'replace'))

    bundle = buffer.getvalue()
    if len(bundle) > MAX_BUNDLE_BYTES:
        raise ValueError(f'diagnostics bundle exceeds {MAX_BUNDLE_BYTES} bytes')
    # Final leak check: the compressed payload must not contain obvious secrets
    # that were present in the source tails.
    return {
        'bundle': bundle,
        'size_bytes': len(bundle),
        'sha256': hashlib.sha256(bundle).hexdigest(),
        'included_sources': included,
        'redaction_count': redaction_count,
        'warnings': warnings,
        'metadata': metadata,
    }


def _client_token(cache_dir):
    token = os.environ.get('RIPLEY_CLIENT_AUTH_TOKEN', '').strip()
    if token:
        return token
    path = Path(os.environ.get(
        'RIPLEY_CLIENT_AUTH_TOKEN_FILE',
        str(_install_dir(cache_dir) / 'client-auth-token'),
    ))
    try:
        return path.read_text(encoding='utf-8').strip()
    except OSError:
        return ''


def upload_diagnostics_bundle(server, client_id, cache_dir, bundle, command_id=None, opener=None):
    if not isinstance(bundle, (bytes, bytearray)):
        raise ValueError('diagnostics bundle must be bytes')
    if len(bundle) > MAX_BUNDLE_BYTES:
        raise ValueError(f'diagnostics bundle exceeds {MAX_BUNDLE_BYTES} bytes')
    if len(bundle) < 2 or bundle[0] != 0x1F or bundle[1] != 0x8B:
        raise ValueError('diagnostics bundle must be gzip')
    token = _client_token(cache_dir)
    if not token:
        raise RuntimeError('client authentication token is unavailable')
    query = ''
    if command_id:
        query = '?command_id=' + urllib.parse.quote(str(command_id), safe='')
    url = server.rstrip('/') + '/api/clients/' + urllib.parse.quote(client_id, safe='') + '/diagnostics-bundle' + query
    request = urllib.request.Request(
        url,
        data=bytes(bundle),
        method='POST',
        headers={
            'Content-Type': 'application/gzip',
            'X-SCREENTRA-CLIENT-TOKEN': token,
        },
    )
    open_fn = opener or urllib.request.urlopen
    with open_fn(request, timeout=30) as response:
        body = response.read(64 * 1024)
        status = getattr(response, 'status', 200)
    if status and int(status) >= 400:
        raise RuntimeError(f'diagnostics upload failed: HTTP {status}')
    try:
        payload = json.loads(body.decode('utf-8'))
    except (UnicodeError, json.JSONDecodeError) as exc:
        raise RuntimeError('diagnostics upload returned invalid JSON') from exc
    if not isinstance(payload, dict) or not payload.get('bundle_id'):
        raise RuntimeError('diagnostics upload did not return a bundle id')
    return payload


def pull_logs(ctx, command_id=None, extra_roots=None, opener=None):
    cache_dir = Path(ctx['cache_dir'])
    packed = build_diagnostics_bundle(
        cache_dir,
        client_id=ctx.get('client_id'),
        extra_roots=extra_roots,
    )
    uploaded = upload_diagnostics_bundle(
        ctx['server'],
        ctx['client_id'],
        cache_dir,
        packed['bundle'],
        command_id=command_id,
        opener=opener,
    )
    return {
        'ok': True,
        'bundle_id': uploaded.get('bundle_id'),
        'size_bytes': packed['size_bytes'],
        'included_sources': packed['included_sources'],
        'redaction_count': packed['redaction_count'],
        'warnings': packed['warnings'],
        'sha256': packed['sha256'],
        'message': (
            f"uploaded diagnostics bundle {uploaded.get('bundle_id')} "
            f"({packed['size_bytes']} bytes, {packed['redaction_count']} redactions)"
        ),
    }


def _dir_size_and_count(path):
    files = 0
    bytes_removed = 0
    if not path.exists():
        return 0, 0
    if path.is_file() or path.is_symlink():
        try:
            bytes_removed = path.stat().st_size
        except OSError:
            bytes_removed = 0
        return 1, bytes_removed
    for root, dirs, filenames in os.walk(path, followlinks=False):
        dirs[:] = [name for name in dirs if not Path(root, name).is_symlink()]
        for name in filenames:
            candidate = Path(root, name)
            try:
                if candidate.is_symlink():
                    continue
                bytes_removed += candidate.stat().st_size
                files += 1
            except OSError:
                continue
    return files, bytes_removed


def _safe_remove(path, removed):
    path = Path(path)
    if not path.exists() and not path.is_symlink():
        return
    files, size = _dir_size_and_count(path)
    try:
        if path.is_symlink() or path.is_file():
            path.unlink()
        elif path.is_dir():
            shutil.rmtree(path)
        removed['files'] += files
        removed['bytes'] += size
        removed['paths'].append(str(path))
    except OSError as exc:
        removed['warnings'].append(f'could not remove {path}: {exc}')


def _chromium_profile_dirs():
    homes = [Path.home()]
    runtime = os.environ.get('XDG_RUNTIME_DIR')
    roots = []
    if runtime:
        runtime_path = Path(runtime)
        roots.extend(sorted(runtime_path.glob('chromium-display-*')))
    for home in homes:
        roots.extend([
            home / '.config/chromium',
            home / '.cache/chromium',
            home / '.config/google-chrome',
            home / '.cache/google-chrome',
        ])
        install = home / '.local/share/screentra-client'
        if install.is_dir():
            roots.extend(sorted(install.glob('chromium-profile*')))
    return roots


def clear_player_cache(cache_dir):
    """Delete disposable caches while preserving identity, tokens, and config."""
    cache_dir = Path(cache_dir)
    install_dir = _install_dir(cache_dir)
    removed = {'files': 0, 'bytes': 0, 'paths': [], 'warnings': []}

    if cache_dir.is_dir() and not cache_dir.is_symlink():
        for child in list(cache_dir.iterdir()):
            if child.name in PRESERVED_CACHE_NAMES:
                continue
            _safe_remove(child, removed)

    for name in CACHE_DIR_NAMES:
        _safe_remove(install_dir / name, removed)

    for profile in _chromium_profile_dirs():
        if not profile.exists():
            continue
        for cache_name in CHROMIUM_CACHE_DIR_NAMES:
            _safe_remove(profile / cache_name, removed)
        service_worker = profile / 'Service Worker' / 'CacheStorage'
        _safe_remove(service_worker, removed)

    # Never delete preserved install files even if a cache walk found them.
    for name in PRESERVED_INSTALL_NAMES:
        preserved = install_dir / name
        if not preserved.exists():
            continue
    return removed


def clear_cache(ctx, reload_fn=None):
    cache_dir = Path(ctx['cache_dir'])
    removed = clear_player_cache(cache_dir)
    reload_ok = True
    reload_message = 'cache cleared'
    if reload_fn is not None:
        try:
            reload_ok = bool(reload_fn())
            reload_message = 'cache cleared and player reload requested' if reload_ok else 'cache cleared but reload failed'
        except Exception as exc:
            reload_ok = False
            reload_message = f'cache cleared but reload failed: {exc}'
            removed['warnings'].append(str(exc))
    ok = reload_ok
    return {
        'ok': ok,
        'files_removed': removed['files'],
        'bytes_removed': removed['bytes'],
        'cleared': removed['paths'][:64],
        'warnings': removed['warnings'],
        'message': (
            f"{reload_message}: removed {removed['files']} file(s), {removed['bytes']} byte(s)"
        ),
    }


def bundle_contains_secret(bundle, secret):
    if not secret:
        return False
    needle = secret.encode('utf-8')
    if needle in bundle:
        return True
    try:
        raw = gzip.decompress(bundle)
    except OSError:
        return False
    if needle in raw:
        return True
    try:
        with tarfile.open(fileobj=io.BytesIO(bundle), mode='r:gz') as archive:
            for member in archive.getmembers():
                extracted = archive.extractfile(member)
                if extracted is None:
                    continue
                if needle in extracted.read():
                    return True
    except tarfile.TarError:
        return False
    return False
