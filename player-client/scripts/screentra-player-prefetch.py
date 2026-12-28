#!/usr/bin/env python3
"""Background media prefetch worker and hashed cache for Screentra Cast players.

Older servers that omit ``prefetch_assets`` leave this worker idle. Downloads
never run on the heartbeat or renderer threads.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import threading
import time
import urllib.error
import urllib.request
from datetime import datetime
from pathlib import Path

SHA256_RE = re.compile(r'^[0-9a-f]{64}$')
DEFAULT_QUOTA_BYTES = 2 * 1024 * 1024 * 1024
STATUS_FILE_NAME = 'prefetch-status.json'
INDEX_FILE_NAME = 'index.json'
WORKER_POLL_SECONDS = 5
DOWNLOAD_CHUNK_BYTES = 64 * 1024
MAX_BACKOFF_SECONDS = 300
MIN_BACKOFF_SECONDS = 2
HASH_READ_BYTES = 1024 * 1024

_WORKER_LOCK = threading.Lock()
_WORKER_THREAD = None
_WORKER_STOP = threading.Event()
_WORKER_WAKE = threading.Event()
_WORKER_CONTEXT = {}


def parse_sha256(raw):
    value = str(raw or '').strip().lower()
    if SHA256_RE.fullmatch(value):
        return value
    return None


def media_cache_dir(cache_dir):
    override = os.environ.get('SCREENTRA_MEDIA_CACHE_DIR', '').strip()
    if override:
        return Path(override)
    return Path(cache_dir).resolve().parent / 'media-cache'


def object_path(cache_root, sha256):
    digest = parse_sha256(sha256)
    if digest is None:
        raise ValueError('invalid sha256')
    return Path(cache_root) / digest[:2] / digest


def part_path(cache_root, sha256):
    target = object_path(cache_root, sha256)
    return target.with_name(target.name + '.part')


def status_path(cache_root):
    return Path(cache_root) / STATUS_FILE_NAME


def index_path(cache_root):
    return Path(cache_root) / INDEX_FILE_NAME


def parse_hhmm(raw):
    text = str(raw or '').strip()
    if not text:
        return None
    try:
        parsed = datetime.strptime(text, '%H:%M')
    except ValueError:
        return None
    return parsed.hour * 60 + parsed.minute


def in_quiet_window(now, start, end):
    """Return True when local ``now`` is inside [start, end).

    Windows that cross midnight (for example 22:00-06:00) are supported.
    Missing or equal bounds mean there is no quiet window.
    """
    start_min = parse_hhmm(start)
    end_min = parse_hhmm(end)
    if start_min is None or end_min is None or start_min == end_min:
        return False
    if now is None:
        now = datetime.now()
    current = now.hour * 60 + now.minute
    if start_min < end_min:
        return start_min <= current < end_min
    return current >= start_min or current < end_min


def cap_mbps_for_now(quiet_window, now=None):
    window = quiet_window if isinstance(quiet_window, dict) else {}
    start = window.get('start')
    end = window.get('end')
    quiet = in_quiet_window(now or datetime.now(), start, end)
    key = 'quiet_mbps' if quiet else 'normal_mbps'
    raw = window.get(key)
    if raw is None or raw == '':
        return None
    try:
        value = float(raw)
    except (TypeError, ValueError):
        return None
    if value <= 0:
        return None
    return value


def mbps_to_bytes_per_sec(mbps):
    if mbps is None:
        return 0.0
    try:
        value = float(mbps)
    except (TypeError, ValueError):
        return 0.0
    if value <= 0:
        return 0.0
    return value * 1_000_000.0 / 8.0


class TokenBucket:
    """Byte token bucket. A rate of 0 or None means unlimited."""

    def __init__(self, bytes_per_sec=0.0, now=None, sleeper=None):
        self._now = now or time.monotonic
        self._sleep = sleeper or time.sleep
        self.rate = 0.0
        self.tokens = 0.0
        self.updated = self._now()
        self.set_rate(bytes_per_sec)

    def set_rate(self, bytes_per_sec):
        self._refill()
        try:
            rate = float(bytes_per_sec or 0.0)
        except (TypeError, ValueError):
            rate = 0.0
        if rate < 0:
            rate = 0.0
        self.rate = rate
        if self.rate <= 0:
            self.tokens = 0.0
        else:
            self.tokens = min(self.tokens if self.tokens > 0 else self.rate, self.rate)

    def _refill(self):
        now = self._now()
        elapsed = max(0.0, now - self.updated)
        self.updated = now
        if self.rate <= 0:
            return
        self.tokens = min(self.rate, self.tokens + elapsed * self.rate)

    def consume(self, amount):
        need = max(0, int(amount))
        if need <= 0 or self.rate <= 0:
            return
        while need > 0:
            self._refill()
            take = min(need, self.tokens)
            if take > 0:
                self.tokens -= take
                need -= take
                continue
            wait = min(1.0, max(0.001, (min(need, self.rate) - self.tokens) / self.rate))
            self._sleep(wait)


def quota_bytes(cache_root=None):
    raw = os.environ.get('SCREENTRA_MEDIA_CACHE_QUOTA_BYTES', '').strip()
    if raw:
        try:
            value = int(raw)
            if value > 0:
                return value
        except ValueError:
            pass
    percent_raw = os.environ.get('SCREENTRA_MEDIA_CACHE_QUOTA_PERCENT', '').strip()
    if percent_raw:
        try:
            percent = float(percent_raw)
        except ValueError:
            percent = 0.0
        if percent > 0:
            probe = Path(cache_root) if cache_root else Path('.')
            try:
                usage = shutil.disk_usage(probe if probe.exists() else probe.parent)
                return max(1, int(usage.free * (percent / 100.0)))
            except OSError:
                pass
    return DEFAULT_QUOTA_BYTES


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, 'rb') as handle:
        while True:
            chunk = handle.read(HASH_READ_BYTES)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def file_matches_hash(path, sha256):
    digest = parse_sha256(sha256)
    if digest is None:
        return False
    try:
        if not path.is_file() or path.is_symlink():
            return False
        return sha256_file(path) == digest
    except OSError:
        return False


def _read_json(path, default):
    try:
        with open(path, 'r', encoding='utf-8') as handle:
            data = json.load(handle)
        return data
    except Exception:
        return default


def _atomic_write_json(path, payload, mode=0o644):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + '.tmp')
    with open(tmp, 'w', encoding='utf-8') as handle:
        json.dump(payload, handle, indent=1, sort_keys=True)
        handle.write('\n')
    os.chmod(tmp, mode)
    os.replace(tmp, path)


def _config_paths(cache_dir):
    cache = Path(cache_dir)
    paths = [cache / 'client-config.json']
    try:
        paths.extend(sorted(cache.glob('display-config-*.json')))
    except OSError:
        pass
    return paths


def load_merged_manifest(cache_dir):
    """Merge prefetch manifests from every cached display config.

    Returns None when no config includes ``prefetch_assets`` (older servers).
    """
    assets_by_hash = {}
    versions = []
    quiet_window = None
    saw_field = False
    for path in _config_paths(cache_dir):
        data = _read_json(path, None)
        if not isinstance(data, dict) or 'prefetch_assets' not in data:
            continue
        saw_field = True
        version = str(data.get('prefetch_manifest_version') or '')
        if version:
            versions.append(version)
        if quiet_window is None and isinstance(data.get('prefetch_quiet_window'), dict):
            quiet_window = data.get('prefetch_quiet_window')
        raw_assets = data.get('prefetch_assets')
        if not isinstance(raw_assets, list):
            continue
        for item in raw_assets:
            if not isinstance(item, dict):
                continue
            digest = parse_sha256(item.get('sha256'))
            if digest is None:
                continue
            needed_by = str(item.get('needed_by') or '')
            size = item.get('size')
            try:
                size = max(0, int(size))
            except (TypeError, ValueError):
                size = 0
            paths = []
            for key in ('path', 'upload_path'):
                value = item.get(key)
                if isinstance(value, str) and value.startswith('/uploads/'):
                    paths.append(value)
            extra = item.get('paths')
            if isinstance(extra, list):
                for value in extra:
                    if isinstance(value, str) and value.startswith('/uploads/'):
                        paths.append(value)
            current = assets_by_hash.get(digest)
            if current is None:
                assets_by_hash[digest] = {
                    'sha256': digest,
                    'url': str(item.get('url') or ('/media/by-hash/' + digest)),
                    'size': size,
                    'needed_by': needed_by,
                    'mime': str(item.get('mime') or 'application/octet-stream'),
                    'paths': sorted(set(paths)),
                }
            else:
                if needed_by and (not current['needed_by'] or needed_by < current['needed_by']):
                    current['needed_by'] = needed_by
                if size > current['size']:
                    current['size'] = size
                current['paths'] = sorted(set(current['paths']) | set(paths))
    if not saw_field:
        return None
    assets = list(assets_by_hash.values())
    assets.sort(key=lambda item: (item.get('needed_by') or '', item['sha256']))
    version = hashlib.sha256('|'.join(sorted(versions)).encode('utf-8')).hexdigest() if versions else ''
    return {
        'assets': assets,
        'version': version,
        'quiet_window': quiet_window or {},
    }


def cache_usage_bytes(cache_root):
    total = 0
    root = Path(cache_root)
    if not root.is_dir():
        return 0
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames[:] = [name for name in dirnames if name not in ('.', '..')]
        for name in filenames:
            if name in (STATUS_FILE_NAME, INDEX_FILE_NAME) or name.endswith('.tmp'):
                continue
            path = Path(dirpath) / name
            try:
                if path.is_file() and not path.is_symlink():
                    total += path.stat().st_size
            except OSError:
                continue
    return total


def list_cached_objects(cache_root):
    found = []
    root = Path(cache_root)
    if not root.is_dir():
        return found
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames[:] = [name for name in dirnames if len(name) == 2]
        for name in filenames:
            digest = parse_sha256(name)
            if digest is None:
                continue
            path = Path(dirpath) / name
            try:
                stat = path.stat()
            except OSError:
                continue
            found.append({
                'sha256': digest,
                'path': path,
                'size': stat.st_size,
                'mtime': stat.st_mtime,
                'atime': getattr(stat, 'st_atime', stat.st_mtime),
            })
    return found


def evict_lru(cache_root, protected_hashes, quota):
    """Drop least-recently-used objects that are not in the current manifest."""
    protected = {parse_sha256(item) for item in protected_hashes}
    protected.discard(None)
    objects = list_cached_objects(cache_root)
    usage = cache_usage_bytes(cache_root)
    if usage <= quota:
        return usage
    candidates = [item for item in objects if item['sha256'] not in protected]
    candidates.sort(key=lambda item: (item['atime'], item['mtime'], item['sha256']))
    for item in candidates:
        if usage <= quota:
            break
        try:
            item['path'].unlink()
            usage = max(0, usage - item['size'])
        except OSError:
            continue
        part = item['path'].with_name(item['path'].name + '.part')
        try:
            part.unlink()
        except OSError:
            pass
    return cache_usage_bytes(cache_root)


def write_index(cache_root, manifest):
    paths = {}
    present = {}
    assets = (manifest or {}).get('assets') or []
    for asset in assets:
        digest = asset['sha256']
        target = object_path(cache_root, digest)
        ready = file_matches_hash(target, digest)
        present[digest] = ready
        for upload in asset.get('paths') or []:
            paths[upload] = digest
        paths['/media/by-hash/' + digest] = digest
        paths[asset.get('url') or ''] = digest
    paths.pop('', None)
    payload = {
        'version': (manifest or {}).get('version') or '',
        'paths': paths,
        'present': present,
        'assets': [
            {
                'sha256': asset['sha256'],
                'mime': asset.get('mime'),
                'size': asset.get('size'),
                'needed_by': asset.get('needed_by'),
                'paths': asset.get('paths') or [],
            }
            for asset in assets
        ],
    }
    _atomic_write_json(index_path(cache_root), payload)
    return payload


def compute_status(cache_root, manifest, last_error=None, quota=None):
    quota = DEFAULT_QUOTA_BYTES if quota is None else int(quota)
    assets = (manifest or {}).get('assets') or []
    ready = 0
    bytes_ready = 0
    bytes_total = 0
    for asset in assets:
        size = int(asset.get('size') or 0)
        bytes_total += size
        target = object_path(cache_root, asset['sha256'])
        if file_matches_hash(target, asset['sha256']):
            ready += 1
            try:
                bytes_ready += target.stat().st_size
            except OSError:
                bytes_ready += size
    cache_bytes = cache_usage_bytes(cache_root)
    status = {
        'ready': ready,
        'total': len(assets),
        'bytes_ready': bytes_ready,
        'bytes_total': bytes_total,
        'last_error': last_error,
        'cache_bytes': cache_bytes,
        'quota_bytes': quota,
    }
    if manifest and bytes_total > quota:
        shortfall = bytes_total - quota
        status['last_error'] = last_error or (
            'quota shortfall: manifest needs %d bytes, quota is %d bytes (%d short)'
            % (bytes_total, quota, shortfall)
        )
        status['shortfall_bytes'] = shortfall
    return status


def write_status(cache_root, status):
    _atomic_write_json(status_path(cache_root), status)
    return status


def read_status(cache_dir):
    root = media_cache_dir(cache_dir)
    data = _read_json(status_path(root), None)
    if not isinstance(data, dict):
        return None
    allowed = (
        'ready', 'total', 'bytes_ready', 'bytes_total', 'last_error',
        'cache_bytes', 'quota_bytes',
    )
    out = {}
    for key in allowed:
        if key not in data:
            continue
        value = data[key]
        if key == 'last_error':
            if value is None:
                out[key] = None
            else:
                out[key] = str(value)[:400]
        else:
            try:
                out[key] = max(0, int(value))
            except (TypeError, ValueError):
                continue
    return out or None


def _download_url(server, asset):
    url = str(asset.get('url') or '')
    if url.startswith('http://') or url.startswith('https://'):
        return url
    if not url.startswith('/'):
        url = '/media/by-hash/' + asset['sha256']
    return server.rstrip('/') + url


def download_asset(
    server,
    asset,
    cache_root,
    bucket,
    opener,
    headers=None,
    timeout=30,
):
    """Download one hashed object, resuming a ``.part`` file when possible."""
    digest = parse_sha256(asset.get('sha256'))
    if digest is None:
        raise ValueError('invalid sha256')
    root = Path(cache_root)
    target = object_path(root, digest)
    partial = part_path(root, digest)
    target.parent.mkdir(parents=True, exist_ok=True)
    if file_matches_hash(target, digest):
        try:
            os.utime(target, None)
        except OSError:
            pass
        return target
    if target.exists():
        try:
            target.unlink()
        except OSError:
            pass
    existing = 0
    if partial.is_file() and not partial.is_symlink():
        try:
            existing = partial.stat().st_size
        except OSError:
            existing = 0
    request_headers = dict(headers or {})
    if existing > 0:
        request_headers['Range'] = 'bytes=%d-' % existing
    req = urllib.request.Request(_download_url(server, asset), headers=request_headers)
    try:
        response = opener(req, timeout=timeout)
    except urllib.error.HTTPError as error:
        if error.code == 416 and existing > 0:
            try:
                partial.unlink()
            except OSError:
                pass
            return download_asset(
                server, asset, cache_root, bucket, opener, headers=headers, timeout=timeout
            )
        raise
    try:
        status = getattr(response, 'status', None) or getattr(response, 'code', 200)
        mode = 'ab' if existing > 0 and status == 206 else 'wb'
        if mode == 'wb':
            existing = 0
        expected = asset.get('size')
        try:
            expected = int(expected) if expected is not None else None
        except (TypeError, ValueError):
            expected = None
        with open(partial, mode) as handle:
            while True:
                chunk = response.read(DOWNLOAD_CHUNK_BYTES)
                if not chunk:
                    break
                if bucket is not None:
                    bucket.consume(len(chunk))
                handle.write(chunk)
        if expected is not None and expected > 0:
            actual = partial.stat().st_size
            if actual < expected:
                raise IOError('incomplete download: %d of %d bytes' % (actual, expected))
        if not file_matches_hash(partial, digest):
            try:
                partial.unlink()
            except OSError:
                pass
            if target.exists():
                try:
                    target.unlink()
                except OSError:
                    pass
            raise ValueError('sha256 mismatch')
        os.chmod(partial, 0o644)
        os.replace(partial, target)
        return target
    finally:
        try:
            response.close()
        except Exception:
            pass


def prefetch_once(
    server,
    cache_dir,
    opener=None,
    headers=None,
    now=None,
    bucket=None,
    quota=None,
):
    cache_root = media_cache_dir(cache_dir)
    cache_root.mkdir(parents=True, exist_ok=True)
    manifest = load_merged_manifest(cache_dir)
    quota = quota_bytes(cache_root) if quota is None else int(quota)
    if manifest is None:
        status = {
            'ready': 0,
            'total': 0,
            'bytes_ready': 0,
            'bytes_total': 0,
            'last_error': None,
            'cache_bytes': cache_usage_bytes(cache_root),
            'quota_bytes': quota,
        }
        write_status(cache_root, status)
        return status
    opener = opener or urllib.request.urlopen
    cap = cap_mbps_for_now(manifest.get('quiet_window'), now=now)
    rate = mbps_to_bytes_per_sec(cap)
    if bucket is None:
        bucket = TokenBucket(rate)
    else:
        bucket.set_rate(rate)
    protected = [asset['sha256'] for asset in manifest['assets']]
    evict_lru(cache_root, protected, quota)
    last_error = None
    remaining = max(0, quota - cache_usage_bytes(cache_root))
    for asset in manifest['assets']:
        target = object_path(cache_root, asset['sha256'])
        if file_matches_hash(target, asset['sha256']):
            continue
        size = int(asset.get('size') or 0)
        if size > quota:
            last_error = 'asset %s exceeds quota' % asset['sha256']
            continue
        if size > remaining and cache_usage_bytes(cache_root) + size > quota:
            last_error = (
                'quota shortfall: stopped before %s (%d bytes needed, %d remaining)'
                % (asset['sha256'], size, remaining)
            )
            break
        try:
            download_asset(
                server,
                asset,
                cache_root,
                bucket,
                opener,
                headers=headers,
            )
        except Exception as error:
            last_error = str(error)[:400]
            break
        remaining = max(0, quota - cache_usage_bytes(cache_root))
    evict_lru(cache_root, protected, quota)
    write_index(cache_root, manifest)
    status = compute_status(cache_root, manifest, last_error=last_error, quota=quota)
    write_status(cache_root, status)
    return status


def cached_file_for_url(url, cache_dir):
    """Return the local cached file for a layout URL when it is present."""
    value = str(url or '')
    root = media_cache_dir(cache_dir)
    digest = None
    if value.startswith('/media/by-hash/'):
        digest = parse_sha256(value[len('/media/by-hash/'):])
    elif parse_sha256(value):
        digest = parse_sha256(value)
    else:
        index = _read_json(index_path(root), {})
        mapping = index.get('paths') if isinstance(index, dict) else None
        if isinstance(mapping, dict):
            digest = parse_sha256(mapping.get(value))
        if digest is None:
            manifest = load_merged_manifest(cache_dir)
            if manifest:
                for asset in manifest['assets']:
                    if value in (asset.get('paths') or []) or value == asset.get('url'):
                        digest = asset['sha256']
                        break
    if digest is None:
        return None
    target = object_path(root, digest)
    if file_matches_hash(target, digest):
        try:
            os.utime(target, None)
        except OSError:
            pass
        return target
    return None


def renderer_asset_url(url, cache_dir, server_url=''):
    """Map a layout media URL to a local cache URL, or the previous server URL."""
    value = str(url or '')
    cached = cached_file_for_url(value, cache_dir)
    if cached is not None:
        digest = cached.name
        return '/media-cache/' + digest
    if value.startswith('/uploads/') and server_url:
        return str(server_url).rstrip('/') + value
    return value


def media_index_for_renderer(cache_dir):
    root = media_cache_dir(cache_dir)
    index = _read_json(index_path(root), {})
    mapping = {}
    if isinstance(index, dict) and isinstance(index.get('paths'), dict):
        present = index.get('present') if isinstance(index.get('present'), dict) else {}
        for path, digest in index['paths'].items():
            parsed = parse_sha256(digest)
            if parsed and present.get(parsed) and cached_file_for_url('/media/by-hash/' + parsed, cache_dir):
                mapping[str(path)] = parsed
    return mapping


def notify_prefetch_worker():
    _WORKER_WAKE.set()


def _worker_loop():
    backoff = MIN_BACKOFF_SECONDS
    last_version = None
    bucket = TokenBucket(0)
    while not _WORKER_STOP.is_set():
        context = dict(_WORKER_CONTEXT)
        server = context.get('server')
        cache_dir = context.get('cache_dir')
        opener = context.get('opener')
        headers_fn = context.get('headers_fn')
        if not server or not cache_dir:
            _WORKER_WAKE.wait(WORKER_POLL_SECONDS)
            _WORKER_WAKE.clear()
            continue
        try:
            headers = headers_fn() if callable(headers_fn) else (headers_fn or {})
            manifest = load_merged_manifest(cache_dir)
            version = None if manifest is None else manifest.get('version')
            status = prefetch_once(
                server,
                cache_dir,
                opener=opener,
                headers=headers,
                bucket=bucket,
            )
            if status.get('last_error'):
                time.sleep(backoff)
                backoff = min(MAX_BACKOFF_SECONDS, backoff * 2)
            else:
                backoff = MIN_BACKOFF_SECONDS
            last_version = version
        except Exception as error:
            try:
                root = media_cache_dir(cache_dir)
                root.mkdir(parents=True, exist_ok=True)
                write_status(root, {
                    'ready': 0,
                    'total': 0,
                    'bytes_ready': 0,
                    'bytes_total': 0,
                    'last_error': str(error)[:400],
                    'cache_bytes': cache_usage_bytes(root),
                    'quota_bytes': quota_bytes(root),
                })
            except Exception:
                pass
            time.sleep(backoff)
            backoff = min(MAX_BACKOFF_SECONDS, backoff * 2)
        _WORKER_WAKE.wait(WORKER_POLL_SECONDS)
        _WORKER_WAKE.clear()
        if last_version is not None:
            current = load_merged_manifest(cache_dir)
            current_version = None if current is None else current.get('version')
            if current_version != last_version:
                continue


def start_prefetch_worker(server, cache_dir, opener=None, headers_fn=None):
    """Start the daemon worker once. Heartbeats only update its context."""
    global _WORKER_THREAD
    with _WORKER_LOCK:
        _WORKER_CONTEXT['server'] = server
        _WORKER_CONTEXT['cache_dir'] = cache_dir
        _WORKER_CONTEXT['opener'] = opener
        _WORKER_CONTEXT['headers_fn'] = headers_fn
        if _WORKER_THREAD is not None and _WORKER_THREAD.is_alive():
            notify_prefetch_worker()
            return _WORKER_THREAD
        _WORKER_STOP.clear()
        _WORKER_THREAD = threading.Thread(
            target=_worker_loop,
            name='media-prefetch',
            daemon=True,
        )
        _WORKER_THREAD.start()
        return _WORKER_THREAD


def stop_prefetch_worker():
    _WORKER_STOP.set()
    _WORKER_WAKE.set()
