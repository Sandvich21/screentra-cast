#!/usr/bin/env python3
"""Screentra Cast client unadopted-state, announcements, and PAKE adoption.

While the player has no server URL, this helper keeps a rotating 6-digit
adoption code on disk, broadcasts SCREENTRA_CLIENT_ANNOUNCE_V1 over UDP,
sends the same datagram as unicast to discovered candidate servers, and
serves a SPAKE2 adoption handshake on TCP port 3912. The 6-digit code
and the client auth token are never sent in announcements or in the
adoption response. Candidate addresses are announce targets only; the
player never trusts them until PAKE adoption succeeds.
"""
from __future__ import annotations

import argparse
import glob
import hashlib
import hmac
import ipaddress
import json
import os
import secrets
import socket
import ssl
import stat
import struct
import sys
import tempfile
import threading
import time
from pathlib import Path
from urllib.parse import urlparse

CODE_TTL_SECONDS = 900
MAX_FAILED_ATTEMPTS = 5
STATE_FILENAME = 'adoption-state.json'
SERVER_FILENAME = 'server'
SERVERS_JSON_FILENAME = 'servers.json'
CA_FILENAME = 'screentra-cast-signage-ca.crt'
IDENTITY_FILENAME = 'adoption-identity.key'
CLIENT_ID_FILENAME = 'client-id'
TOKEN_FILENAME = 'client-auth-token'
STATE_MODE = 0o600
CA_MODE = 0o644
MAX_STATE_BYTES = 4096
MAX_SERVER_FILE_BYTES = 4096
MAX_CA_PEM_BYTES = 64 * 1024
MAX_IDENTITY_BYTES = 64
MAX_CLIENT_ID_BYTES = 256
MAX_SERVERS_LIST = 16
MAX_SITE_TAG_CHARS = 64
DEFAULT_POLL_SECONDS = 2.0
ADOPTED_IDLE_POLL_SECONDS = 15.0
DEFAULT_ANNOUNCE_PORT = 3911
DEFAULT_ADOPTION_PORT = 3912
DEFAULT_ANNOUNCE_INTERVAL = 5.0
DEFAULT_ANNOUNCE_TARGET = '255.255.255.255'
DEFAULT_TARGET_REFRESH_SECONDS = 60.0
MAX_UNICAST_TARGETS = 16
MAX_ANNOUNCE_TARGET_LINES = 64
MAX_ANNOUNCE_TARGETS_BYTES = 8192
MAX_RESOLV_CONF_BYTES = 8192
MAX_DHCP_LEASE_BYTES = 16384
MAX_SEARCH_DOMAINS = 8
MAX_NAMESERVERS = 3
DNS_QUERY_TIMEOUT_SECONDS = 0.3
GETADDRINFO_TIMEOUT_SECONDS = 0.4
DISCOVERY_BUDGET_SECONDS = 1.5
DNS_SD_SERVICE = '_screentra._tcp'
PREDICTABLE_HOST_PREFIXES = ('screentra', 'screentra-cast')
HOME_ARPA_DOMAIN = 'home.arpa'
ETC_ANNOUNCE_TARGETS = '/etc/screentra-cast/announce-targets'
ANNOUNCE_TARGETS_FILENAME = 'announce-targets'
DNS_TYPE_A = 1
DNS_TYPE_PTR = 12
DNS_TYPE_AAAA = 28
DNS_TYPE_SRV = 33
DNS_CLASS_IN = 1
DHCP_LEASE_GLOBS = (
    '/var/lib/dhcp/dhclient*.leases',
    '/var/lib/dhcp/dhclient.leases',
    '/var/lib/dhclient/dhclient*.leases',
    '/var/lib/NetworkManager/*.lease',
    '/var/lib/NetworkManager/internal-*.lease',
    '/run/NetworkManager/*.lease',
    '/var/lib/dhcpcd/*.lease',
    '/var/lib/dhcpcd5/*.lease',
    '/run/systemd/netif/leases/*',
    '/var/lib/systemd/network/*lease*',
)
DHCP_HINT_KEYS = (
    'screentra-server',
    'screentra_server',
    'screentra-cast-server',
    'screentra_cast_server',
    'screentra-server-url',
    'screentra_server_url',
)
PAUSE_INITIAL_SECONDS = 60
PAUSE_MAX_SECONDS = 900
FRAME_MAX_BYTES = 65536
HANDSHAKE_TIMEOUT_SECONDS = 5.0
PAYLOAD_TIMEOUT_SECONDS = 10.0
LISTEN_BACKLOG = 8
ANNOUNCE_PROTOCOL = 'SCREENTRA_CLIENT_ANNOUNCE_V1'
ADOPTION_PROTOCOL = 'SCREENTRA_CLIENT_ADOPTION_V1'
SPAKE_A_IDENTITY = b'screentra-cast-adopter'
SPAKE_AAD_PREFIX = b'SCREENTRA_CLIENT_ADOPTION_V1'
W_HASH_PREFIX = b'screentra-cast-adoption-w-v1\0'
AEAD_INFO = b'screentra-adoption-keys-v1'
AEAD_FRAME_AAD = b'SCREENTRA_CLIENT_ADOPTION_V1'
DIR_ADOPTER_TO_PLAYER = 1
DIR_PLAYER_TO_ADOPTER = 2
CONFIRM_MAC_BYTES = 32
SPAKE_SHARE_BYTES = 32
NONCE_BYTES = 16

# RFC 8032 / RFC 9382 edwards25519 constants.
_P = 2**255 - 19
_L = 2**252 + 27742317777372353535851937790883648493
_D = (-121665 * pow(121666, _P - 2, _P)) % _P
_SQRT_M1 = pow(2, (_P - 1) // 4, _P)
_BY = (4 * pow(5, _P - 2, _P)) % _P
_BX = 15112221349535400772501151409588531511454012693041857206046113283949847762202
_M_HEX = 'd048032c6ea0b6d697ddc2e86bda85a33adac920f1bf18e1b0c6d166a5cecdaf'
_N_HEX = 'd3bfb518f44f3430f29d0c92af503865a1ed3281dc69b35dd868ba85f886c4ab'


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


def ca_file_path(install_dir=None) -> Path:
    return client_install_dir(install_dir) / CA_FILENAME


def identity_key_path(install_dir=None) -> Path:
    return client_install_dir(install_dir) / IDENTITY_FILENAME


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


def _read_bounded_bytes(path: Path, maximum: int) -> bytes:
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
    return raw


def _read_bounded_text(path: Path, maximum: int) -> str:
    return _read_bounded_bytes(path, maximum).decode('utf-8')


def _atomic_write_bytes(path: Path, payload: bytes, mode: int) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=f'.{path.name}.', suffix='.tmp', dir=str(path.parent)
    )
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, 'wb') as handle:
            handle.write(payload)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(temporary, mode)
        os.replace(temporary, path)
        os.chmod(path, mode)
        temporary = None
    finally:
        if temporary is not None:
            try:
                temporary.unlink()
            except FileNotFoundError:
                pass


def _atomic_write_state(path: Path, payload: dict) -> None:
    text = json.dumps(payload, indent=2, sort_keys=True) + '\n'
    _atomic_write_bytes(path, text.encode('utf-8'), STATE_MODE)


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
        paused_until = float(raw.get('paused_until', 0) or 0)
        pause_seconds = int(raw.get('pause_seconds', 0) or 0)
    except (TypeError, ValueError):
        return None
    if attempts < 0:
        attempts = 0
    if pause_seconds < 0:
        pause_seconds = 0
    if pause_seconds > PAUSE_MAX_SECONDS:
        pause_seconds = PAUSE_MAX_SECONDS
    state = {'code': code, 'expires_at': expires_at, 'attempts': attempts}
    if paused_until > 0:
        state['paused_until'] = paused_until
    if pause_seconds > 0:
        state['pause_seconds'] = pause_seconds
    return state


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


def adoption_paused(state: dict | None, now=None) -> bool:
    if not state:
        return False
    now = time.time() if now is None else float(now)
    return now < float(state.get('paused_until') or 0)


def rotate_adoption_code(install_dir=None, now=None, paused_until=None, pause_seconds=None) -> dict:
    """Issue a fresh code, reset attempts, and persist it with 0600 permissions."""
    now = time.time() if now is None else float(now)
    previous = load_adoption_state(install_dir) or {}
    state = {
        'code': generate_adoption_code(),
        'expires_at': now + CODE_TTL_SECONDS,
        'attempts': 0,
    }
    keep_pause = previous.get('pause_seconds') if pause_seconds is None else pause_seconds
    keep_until = previous.get('paused_until') if paused_until is None else paused_until
    if keep_pause:
        state['pause_seconds'] = int(keep_pause)
    if keep_until:
        state['paused_until'] = float(keep_until)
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
        paused_until = None if state is None else state.get('paused_until')
        pause_seconds = None if state is None else state.get('pause_seconds')
        return rotate_adoption_code(
            install_dir, now=now, paused_until=paused_until, pause_seconds=pause_seconds
        )
    return state


def current_adoption_code(install_dir=None, now=None) -> str | None:
    state = ensure_adoption_code(install_dir, now=now)
    if not state:
        return None
    return state['code']


def record_failed_attempt(install_dir=None, now=None) -> dict | None:
    """Count a failed adoption attempt and rotate the code after five failures."""
    now = time.time() if now is None else float(now)
    if is_adopted(install_dir):
        clear_adoption_state(install_dir)
        return None
    state = ensure_adoption_code(install_dir, now=now)
    if state is None:
        return None
    attempts = int(state['attempts']) + 1
    if attempts >= MAX_FAILED_ATTEMPTS:
        previous_pause = int(state.get('pause_seconds') or 0)
        pause_seconds = PAUSE_INITIAL_SECONDS if previous_pause <= 0 else min(
            PAUSE_MAX_SECONDS, previous_pause * 2
        )
        return rotate_adoption_code(
            install_dir,
            now=now,
            paused_until=now + pause_seconds,
            pause_seconds=pause_seconds,
        )
    state['attempts'] = attempts
    return save_adoption_state(state, install_dir)


def mark_adopted(install_dir=None) -> None:
    """Clear adoption state after a successful adoption writes the server file."""
    clear_adoption_state(install_dir)


# --- edwards25519 (RFC 8032) -------------------------------------------------

def _inv(value: int) -> int:
    return pow(value, _P - 2, _P)


def _recover_x(y: int, sign: int) -> int | None:
    y2 = (y * y) % _P
    u = (y2 - 1) % _P
    v = (_D * y2 + 1) % _P
    if v == 0:
        return None
    xx = (u * _inv(v)) % _P
    x = pow(xx, (_P + 3) // 8, _P)
    if (x * x - xx) % _P != 0:
        x = (x * _SQRT_M1) % _P
    if (x * x - xx) % _P != 0:
        return None
    if x == 0 and sign:
        return None
    if (x & 1) != sign:
        x = _P - x
    return x


def _encode_point(point) -> bytes:
    x, y, z, _t = point
    zinv = _inv(z)
    x = (x * zinv) % _P
    y = (y * zinv) % _P
    encoded = bytearray(y.to_bytes(32, 'little'))
    encoded[31] |= (x & 1) << 7
    return bytes(encoded)


def _decode_point(data: bytes):
    if not isinstance(data, (bytes, bytearray)) or len(data) != 32:
        raise ValueError('invalid edwards25519 encoding')
    raw = bytes(data)
    y = int.from_bytes(raw, 'little')
    sign = y >> 255
    y &= (1 << 255) - 1
    if y >= _P:
        raise ValueError('non-canonical edwards25519 encoding')
    x = _recover_x(y, sign)
    if x is None:
        raise ValueError('edwards25519 point is not on the curve')
    point = (x, y, 1, (x * y) % _P)
    if _is_identity(point):
        raise ValueError('identity point is not allowed')
    if not _is_identity(_scalarmult(_L, point)):
        raise ValueError('point is not in the prime-order subgroup')
    return point


def _is_identity(point) -> bool:
    x, y, z, _t = point
    return x % _P == 0 and (y - z) % _P == 0


def _point_add(p, q):
    x1, y1, z1, t1 = p
    x2, y2, z2, t2 = q
    a = ((y1 - x1) * (y2 - x2)) % _P
    b = ((y1 + x1) * (y2 + x2)) % _P
    c = (2 * _D * t1 * t2) % _P
    d = (2 * z1 * z2) % _P
    e = (b - a) % _P
    f = (d - c) % _P
    g = (d + c) % _P
    h = (b + a) % _P
    return ((e * f) % _P, (g * h) % _P, (f * g) % _P, (e * h) % _P)


def _point_double(p):
    x1, y1, z1, _t1 = p
    a = (x1 * x1) % _P
    b = (y1 * y1) % _P
    c = (2 * z1 * z1) % _P
    h = (a + b) % _P
    e = (h - ((x1 + y1) * (x1 + y1))) % _P
    g = (a - b) % _P
    f = (c + g) % _P
    return ((e * f) % _P, (g * h) % _P, (f * g) % _P, (e * h) % _P)


def _point_neg(p):
    x, y, z, t = p
    return ((-x) % _P, y, z, (-t) % _P)


def _scalarmult(scalar: int, point):
    scalar = int(scalar) % _L
    result = (0, 1, 1, 0)
    addend = point
    while scalar:
        if scalar & 1:
            result = _point_add(result, addend)
        addend = _point_double(addend)
        scalar >>= 1
    return result


_BASE = (_BX, _BY, 1, (_BX * _BY) % _P)
_M_POINT = _decode_point(bytes.fromhex(_M_HEX))
_N_POINT = _decode_point(bytes.fromhex(_N_HEX))


def _random_scalar() -> int:
    while True:
        value = int.from_bytes(secrets.token_bytes(64), 'little') % _L
        if value != 0:
            return value


def password_scalar(code: str) -> int:
    if not _valid_code(code):
        raise ValueError('adoption code must be 6 digits')
    digest = hashlib.sha512(W_HASH_PREFIX + code.encode('ascii')).digest()
    scalar = int.from_bytes(digest, 'little') % _L
    if scalar == 0:
        raise ValueError('adoption password scalar is invalid')
    return scalar


def _w_bytes(w: int) -> bytes:
    return int(w).to_bytes(32, 'big')


def _len_prefix(data: bytes) -> bytes:
    return len(data).to_bytes(8, 'little') + data


def hkdf_extract(salt: bytes, ikm: bytes) -> bytes:
    if not salt:
        salt = bytes(hashlib.sha256().digest_size)
    return hmac.new(salt, ikm, hashlib.sha256).digest()


def hkdf_expand(prk: bytes, info: bytes, length: int) -> bytes:
    if length <= 0 or length > 255 * 32:
        raise ValueError('invalid HKDF length')
    output = b''
    block = b''
    counter = 1
    while len(output) < length:
        block = hmac.new(prk, block + info + bytes([counter]), hashlib.sha256).digest()
        output += block
        counter += 1
    return output[:length]


def hkdf(ikm: bytes, salt: bytes, info: bytes, length: int) -> bytes:
    return hkdf_expand(hkdf_extract(salt, ikm), info, length)


# --- ChaCha20-Poly1305 (RFC 8439) -------------------------------------------

def _rotl32(value: int, bits: int) -> int:
    return ((value << bits) & 0xFFFFFFFF) | (value >> (32 - bits))


def _quarter_round(state, a, b, c, d):
    state[a] = (state[a] + state[b]) & 0xFFFFFFFF
    state[d] = _rotl32(state[d] ^ state[a], 16)
    state[c] = (state[c] + state[d]) & 0xFFFFFFFF
    state[b] = _rotl32(state[b] ^ state[c], 12)
    state[a] = (state[a] + state[b]) & 0xFFFFFFFF
    state[d] = _rotl32(state[d] ^ state[a], 8)
    state[c] = (state[c] + state[d]) & 0xFFFFFFFF
    state[b] = _rotl32(state[b] ^ state[c], 7)


def _chacha20_block(key: bytes, counter: int, nonce: bytes) -> bytes:
    constants = (0x61707865, 0x3320646E, 0x79622D32, 0x6B206574)
    state = list(constants)
    state.extend(struct.unpack('<8I', key))
    state.append(counter & 0xFFFFFFFF)
    state.extend(struct.unpack('<3I', nonce))
    working = state[:]
    for _ in range(10):
        _quarter_round(working, 0, 4, 8, 12)
        _quarter_round(working, 1, 5, 9, 13)
        _quarter_round(working, 2, 6, 10, 14)
        _quarter_round(working, 3, 7, 11, 15)
        _quarter_round(working, 0, 5, 10, 15)
        _quarter_round(working, 1, 6, 11, 12)
        _quarter_round(working, 2, 7, 8, 13)
        _quarter_round(working, 3, 4, 9, 14)
    out = [(working[i] + state[i]) & 0xFFFFFFFF for i in range(16)]
    return struct.pack('<16I', *out)


def _chacha20_xor(key: bytes, nonce: bytes, data: bytes, counter: int = 1) -> bytes:
    output = bytearray()
    offset = 0
    block_counter = counter
    while offset < len(data):
        block = _chacha20_block(key, block_counter, nonce)
        chunk = data[offset:offset + 64]
        output.extend(a ^ b for a, b in zip(chunk, block))
        offset += 64
        block_counter += 1
    return bytes(output)


def _poly1305(key: bytes, message: bytes) -> bytes:
    r = int.from_bytes(key[:16], 'little') & 0x0FFFFFFC0FFFFFFC0FFFFFFC0FFFFFFF
    s = int.from_bytes(key[16:], 'little')
    acc = 0
    p = (1 << 130) - 5
    for offset in range(0, len(message), 16):
        chunk = message[offset:offset + 16]
        n = int.from_bytes(chunk + b'\x01', 'little')
        acc = ((acc + n) * r) % p
    acc = (acc + s) % (1 << 128)
    return acc.to_bytes(16, 'little')


def _pad16(data: bytes) -> bytes:
    if len(data) % 16 == 0:
        return b''
    return b'\x00' * (16 - (len(data) % 16))


def chacha20_poly1305_encrypt(key: bytes, nonce: bytes, plaintext: bytes, aad: bytes) -> bytes:
    if len(key) != 32 or len(nonce) != 12:
        raise ValueError('invalid ChaCha20-Poly1305 key or nonce')
    otk = _chacha20_block(key, 0, nonce)[:32]
    ciphertext = _chacha20_xor(key, nonce, plaintext, counter=1)
    mac_data = aad + _pad16(aad) + ciphertext + _pad16(ciphertext)
    mac_data += len(aad).to_bytes(8, 'little') + len(ciphertext).to_bytes(8, 'little')
    return ciphertext + _poly1305(otk, mac_data)


def chacha20_poly1305_decrypt(key: bytes, nonce: bytes, payload: bytes, aad: bytes) -> bytes:
    if len(payload) < 16:
        raise ValueError('AEAD payload is truncated')
    ciphertext, tag = payload[:-16], payload[-16:]
    otk = _chacha20_block(key, 0, nonce)[:32]
    mac_data = aad + _pad16(aad) + ciphertext + _pad16(ciphertext)
    mac_data += len(aad).to_bytes(8, 'little') + len(ciphertext).to_bytes(8, 'little')
    expected = _poly1305(otk, mac_data)
    if not hmac.compare_digest(expected, tag):
        raise ValueError('AEAD authentication failed')
    return _chacha20_xor(key, nonce, ciphertext, counter=1)


def _aead_nonce(direction: int, counter: int) -> bytes:
    return int(direction).to_bytes(4, 'big') + int(counter).to_bytes(8, 'big')


# --- SPAKE2 (RFC 9382, edwards25519) ----------------------------------------

class Spake2Party:
    def __init__(self, role: str, code: str, identity_a: bytes, identity_b: bytes, aad: bytes):
        if role not in ('A', 'B'):
            raise ValueError('SPAKE2 role must be A or B')
        self.role = role
        self.w = password_scalar(code)
        self.identity_a = identity_a
        self.identity_b = identity_b
        self.aad = aad
        self.scalar = _random_scalar()
        mask = _M_POINT if role == 'A' else _N_POINT
        share_point = _point_add(_scalarmult(self.scalar, _BASE), _scalarmult(self.w, mask))
        self.share = _encode_point(share_point)
        self.peer_share = None
        self.transcript = None
        self.ke = None
        self.ka = None
        self.kc_a = None
        self.kc_b = None

    def finish(self, peer_share: bytes) -> None:
        peer = _decode_point(peer_share)
        self.peer_share = bytes(peer_share)
        if self.role == 'A':
            unmasked = _point_add(peer, _point_neg(_scalarmult(self.w, _N_POINT)))
            shared = _scalarmult(8 * self.scalar, unmasked)
            p_a, p_b = self.share, self.peer_share
        else:
            unmasked = _point_add(peer, _point_neg(_scalarmult(self.w, _M_POINT)))
            shared = _scalarmult(8 * self.scalar, unmasked)
            p_a, p_b = self.peer_share, self.share
        if _is_identity(shared):
            raise ValueError('SPAKE2 shared point is the identity')
        encoded_k = _encode_point(shared)
        tt = (
            _len_prefix(self.identity_a)
            + _len_prefix(self.identity_b)
            + _len_prefix(p_a)
            + _len_prefix(p_b)
            + _len_prefix(encoded_k)
            + _len_prefix(_w_bytes(self.w))
        )
        digest = hashlib.sha256(tt).digest()
        self.transcript = tt
        self.ke = digest[:16]
        self.ka = digest[16:]
        confirm = hkdf(self.ka, b'', b'ConfirmationKeys' + self.aad, 32)
        self.kc_a = confirm[:16]
        self.kc_b = confirm[16:]

    def confirmation_mac(self) -> bytes:
        if self.transcript is None:
            raise ValueError('SPAKE2 is not finished')
        key = self.kc_a if self.role == 'A' else self.kc_b
        return hmac.new(key, self.transcript, hashlib.sha256).digest()

    def verify_peer_confirmation(self, mac: bytes) -> bool:
        if self.transcript is None:
            return False
        key = self.kc_b if self.role == 'A' else self.kc_a
        expected = hmac.new(key, self.transcript, hashlib.sha256).digest()
        return hmac.compare_digest(expected, mac)

    def session_keys(self) -> tuple[bytes, bytes]:
        if self.transcript is None or self.ke is None:
            raise ValueError('SPAKE2 is not finished')
        okm = hkdf(hashlib.sha256(self.transcript).digest(), b'', AEAD_INFO, 64)
        return okm[:32], okm[32:]


def adoption_aad(nonce_a: bytes, nonce_b: bytes, client_id: str, pubkey_fingerprint: str) -> bytes:
    return (
        SPAKE_AAD_PREFIX
        + b'\0'
        + nonce_a
        + nonce_b
        + client_id.encode('utf-8')
        + b'\0'
        + pubkey_fingerprint.encode('ascii')
    )


# --- identity, announcements, framing ---------------------------------------

def _ed25519_public_from_seed(seed: bytes) -> bytes:
    digest = hashlib.sha512(seed).digest()
    scalar = int.from_bytes(digest[:32], 'little')
    scalar &= (1 << 254) - 8
    scalar |= 1 << 254
    return _encode_point(_scalarmult(scalar, _BASE))


def ensure_identity_key(install_dir=None) -> tuple[bytes, str]:
    path = identity_key_path(install_dir)
    try:
        seed = _read_bounded_bytes(path, MAX_IDENTITY_BYTES)
        if len(seed) != 32:
            raise ValueError('identity seed has the wrong length')
    except (OSError, ValueError):
        seed = secrets.token_bytes(32)
        _atomic_write_bytes(path, seed, STATE_MODE)
    public = _ed25519_public_from_seed(seed)
    fingerprint = hashlib.sha256(public).hexdigest()
    return public, fingerprint


def read_client_id(install_dir=None) -> str:
    env = os.environ.get('RIPLEY_CLIENT_ID', '').strip()
    if env:
        return env
    path = client_install_dir(install_dir) / CLIENT_ID_FILENAME
    try:
        value = _read_bounded_text(path, MAX_CLIENT_ID_BYTES).strip()
    except (OSError, UnicodeError, ValueError):
        value = ''
    if not value:
        raise ValueError('client id is unavailable')
    return value


def client_version() -> str:
    return (
        os.environ.get('RIPLEY_CLIENT_VERSION', '').strip()
        or os.environ.get('SCREENTRA_CLIENT_VERSION', '').strip()
        or 'unknown'
    )


def announce_port() -> int:
    raw = os.environ.get('SCREENTRA_DISCOVERY_PORT', str(DEFAULT_ANNOUNCE_PORT))
    port = int(raw)
    if not 1 <= port <= 65535:
        raise ValueError('invalid discovery port')
    return port


def adoption_listen_port() -> int:
    raw = os.environ.get('SCREENTRA_ADOPTION_PORT', str(DEFAULT_ADOPTION_PORT))
    port = int(raw)
    if not 1 <= port <= 65535:
        raise ValueError('invalid adoption port')
    return port


def announce_interval() -> float:
    raw = os.environ.get('SCREENTRA_ANNOUNCE_INTERVAL', str(DEFAULT_ANNOUNCE_INTERVAL))
    value = float(raw)
    if value < 0.2 or value > 60:
        raise ValueError('invalid announce interval')
    return value


def announce_target() -> str:
    return os.environ.get('SCREENTRA_ANNOUNCE_TARGET', DEFAULT_ANNOUNCE_TARGET).strip() or DEFAULT_ANNOUNCE_TARGET


def adoption_bind_host() -> str:
    return os.environ.get('SCREENTRA_ADOPTION_BIND', '0.0.0.0').strip() or '0.0.0.0'


def target_refresh_seconds() -> float:
    raw = os.environ.get('SCREENTRA_TARGET_REFRESH_SECONDS', str(DEFAULT_TARGET_REFRESH_SECONDS))
    try:
        value = float(raw)
    except ValueError as exc:
        raise ValueError('invalid target refresh interval') from exc
    if value < 1.0 or value > 3600:
        raise ValueError('invalid target refresh interval')
    return value


def dns_query_port() -> int:
    raw = os.environ.get('SCREENTRA_DNS_PORT', '53')
    port = int(raw)
    if not 1 <= port <= 65535:
        raise ValueError('invalid DNS port')
    return port


# --- cross-VLAN / VPN unicast announce targets ------------------------------

_UNICAST_CACHE_LOCK = threading.Lock()
_UNICAST_CACHE = {'targets': [], 'expires_at': 0.0, 'refreshing': False}


def _bounded_read_text(path: Path, maximum: int, follow_symlinks=False) -> str | None:
    try:
        if follow_symlinks:
            with open(path, 'rb') as handle:
                raw = handle.read(maximum + 1)
        else:
            raw = _read_bounded_bytes(path, maximum)
    except (OSError, UnicodeError, ValueError):
        return None
    if len(raw) > maximum:
        return None
    try:
        return raw.decode('utf-8')
    except UnicodeError:
        return None


def _valid_dns_hostname(value: str) -> bool:
    host = (value or '').strip().rstrip('.')
    if not host or len(host) > 253:
        return False
    if host.startswith('.') or '..' in host:
        return False
    labels = host.split('.')
    for label in labels:
        if not label or len(label) > 63:
            return False
        if label[0] == '-' or label[-1] == '-':
            return False
        if not all(char.isalnum() or char == '-' for char in label):
            return False
    return True


def _parse_ip(value: str):
    try:
        return ipaddress.ip_address(value)
    except ValueError:
        return None


def _canonical_ip(value: str) -> str | None:
    parsed = _parse_ip(value)
    if parsed is None:
        return None
    return str(parsed)


def _is_announce_unicast_ip(value: str) -> bool:
    parsed = _parse_ip(value)
    if parsed is None:
        return False
    if parsed.is_loopback:
        return True
    if parsed.is_unspecified or parsed.is_multicast or parsed.is_reserved:
        return False
    if isinstance(parsed, ipaddress.IPv4Address) and int(parsed) == 0xFFFFFFFF:
        return False
    return True


def _split_host_port(value: str, default_port: int) -> tuple[str, int] | None:
    text = (value or '').strip()
    if not text:
        return None
    host = text
    port = default_port
    if text.startswith('['):
        end = text.find(']')
        if end <= 1:
            return None
        host = text[1:end]
        rest = text[end + 1:]
        if rest:
            if not rest.startswith(':') or not rest[1:].isdigit():
                return None
            port = int(rest[1:])
    elif text.count(':') == 1:
        maybe_host, maybe_port = text.rsplit(':', 1)
        if maybe_port.isdigit() and _parse_ip(text) is None:
            host = maybe_host
            port = int(maybe_port)
    if not 1 <= port <= 65535:
        return None
    host = host.strip()
    if not host:
        return None
    return host, port


def parse_announce_target_line(line: str, default_port=None) -> tuple[str, int] | None:
    """Parse one announce-targets entry into (host, udp_port)."""
    default_port = announce_port() if default_port is None else int(default_port)
    text = (line or '').strip()
    if not text or text.startswith('#'):
        return None
    if '#' in text:
        text = text.split('#', 1)[0].strip()
        if not text:
            return None
    lowered = text.lower()
    if lowered.startswith('http://') or lowered.startswith('https://'):
        parsed = urlparse(text)
        if parsed.scheme not in ('http', 'https') or not parsed.hostname:
            return None
        if parsed.username or parsed.password or parsed.query or parsed.fragment:
            return None
        host = parsed.hostname
        return host, default_port
    split = _split_host_port(text, default_port)
    if split is None:
        return None
    host, port = split
    if _parse_ip(host) is not None:
        return host, port
    if _valid_dns_hostname(host):
        return host.rstrip('.'), port
    return None


def parse_announce_targets_text(text: str, default_port=None) -> list[tuple[str, int]]:
    default_port = announce_port() if default_port is None else int(default_port)
    entries = []
    seen = set()
    if not isinstance(text, str):
        return entries
    for raw_line in text.splitlines():
        if len(entries) >= MAX_ANNOUNCE_TARGET_LINES:
            break
        parsed = parse_announce_target_line(raw_line, default_port=default_port)
        if parsed is None:
            continue
        if parsed in seen:
            continue
        seen.add(parsed)
        entries.append(parsed)
    return entries


def _announce_target_sources(install_dir=None) -> list[str]:
    texts = []
    env_targets = os.environ.get('SCREENTRA_ANNOUNCE_TARGETS', '')
    if env_targets.strip():
        texts.append(env_targets.replace(',', '\n'))
    etc_path = Path(os.environ.get('SCREENTRA_ETC_ANNOUNCE_TARGETS', ETC_ANNOUNCE_TARGETS))
    etc_text = _bounded_read_text(etc_path, MAX_ANNOUNCE_TARGETS_BYTES, follow_symlinks=False)
    if etc_text:
        texts.append(etc_text)
    install_text = _bounded_read_text(
        client_install_dir(install_dir) / ANNOUNCE_TARGETS_FILENAME,
        MAX_ANNOUNCE_TARGETS_BYTES,
        follow_symlinks=False,
    )
    if install_text:
        texts.append(install_text)
    return texts


def load_preseeded_announce_targets(install_dir=None, default_port=None) -> list[tuple[str, int]]:
    default_port = announce_port() if default_port is None else int(default_port)
    entries = []
    seen = set()
    for text in _announce_target_sources(install_dir):
        for item in parse_announce_targets_text(text, default_port=default_port):
            if item in seen:
                continue
            seen.add(item)
            entries.append(item)
            if len(entries) >= MAX_ANNOUNCE_TARGET_LINES:
                return entries
    return entries


def parse_resolv_conf(text: str) -> dict:
    nameservers = []
    search = []
    domain = None
    if not isinstance(text, str):
        return {'nameservers': nameservers, 'search': search}
    for raw_line in text.splitlines():
        line = raw_line.split('#', 1)[0].split(';', 1)[0].strip()
        if not line:
            continue
        parts = line.split()
        if not parts:
            continue
        key = parts[0].lower()
        values = parts[1:]
        if key == 'nameserver' and values:
            address = _canonical_ip(values[0])
            if address and address not in nameservers and len(nameservers) < MAX_NAMESERVERS:
                nameservers.append(address)
        elif key == 'search' and values:
            search = []
            for item in values:
                host = item.rstrip('.').lower()
                if _valid_dns_hostname(host) and host not in search and len(search) < MAX_SEARCH_DOMAINS:
                    search.append(host)
        elif key == 'domain' and values:
            host = values[0].rstrip('.').lower()
            if _valid_dns_hostname(host):
                domain = host
    if not search and domain:
        search = [domain]
    return {'nameservers': nameservers, 'search': search}


def load_resolv_conf(path=None) -> dict:
    resolv_path = Path(path or os.environ.get('SCREENTRA_RESOLV_CONF', '/etc/resolv.conf'))
    text = _bounded_read_text(resolv_path, MAX_RESOLV_CONF_BYTES, follow_symlinks=True)
    if text is None:
        return {'nameservers': [], 'search': []}
    return parse_resolv_conf(text)


def encode_dns_name(name: str) -> bytes:
    host = (name or '').strip().rstrip('.')
    if not host:
        return b'\x00'
    output = bytearray()
    for label in host.split('.'):
        encoded = label.encode('idna')
        if not encoded or len(encoded) > 63:
            raise ValueError('invalid DNS label')
        output.append(len(encoded))
        output.extend(encoded)
    output.append(0)
    if len(output) > 255:
        raise ValueError('DNS name is too long')
    return bytes(output)


def decode_dns_name(message: bytes, offset: int) -> tuple[str, int]:
    labels = []
    jumped = False
    cursor = offset
    seen = set()
    end = offset
    while True:
        if cursor >= len(message):
            raise ValueError('truncated DNS name')
        length = message[cursor]
        if length == 0:
            cursor += 1
            if not jumped:
                end = cursor
            break
        if length & 0xC0 == 0xC0:
            if cursor + 1 >= len(message):
                raise ValueError('truncated DNS pointer')
            pointer = ((length & 0x3F) << 8) | message[cursor + 1]
            if pointer in seen or pointer >= len(message):
                raise ValueError('invalid DNS pointer')
            seen.add(pointer)
            if not jumped:
                end = cursor + 2
            cursor = pointer
            jumped = True
            continue
        if length & 0xC0:
            raise ValueError('invalid DNS label')
        cursor += 1
        if cursor + length > len(message):
            raise ValueError('truncated DNS label')
        labels.append(message[cursor:cursor + length].decode('ascii'))
        cursor += length
        if not jumped:
            end = cursor
        if len(labels) > 127:
            raise ValueError('DNS name is too long')
    return '.'.join(labels).lower(), end


def build_dns_query(name: str, qtype: int, query_id=None) -> bytes:
    ident = secrets.randbelow(65536) if query_id is None else int(query_id) & 0xFFFF
    header = struct.pack('!HHHHHH', ident, 0x0100, 1, 0, 0, 0)
    question = encode_dns_name(name) + struct.pack('!HH', int(qtype), DNS_CLASS_IN)
    return header + question


def parse_dns_message(message: bytes) -> dict:
    if not isinstance(message, (bytes, bytearray)) or len(message) < 12:
        raise ValueError('truncated DNS message')
    ident, flags, qdcount, ancount, nscount, arcount = struct.unpack('!HHHHHH', message[:12])
    offset = 12
    questions = []
    for _ in range(qdcount):
        qname, offset = decode_dns_name(message, offset)
        if offset + 4 > len(message):
            raise ValueError('truncated DNS question')
        qtype, qclass = struct.unpack('!HH', message[offset:offset + 4])
        offset += 4
        questions.append({'name': qname, 'type': qtype, 'class': qclass})
    records = []
    total = ancount + nscount + arcount
    for _ in range(total):
        name, offset = decode_dns_name(message, offset)
        if offset + 10 > len(message):
            raise ValueError('truncated DNS record')
        rtype, rclass, ttl, rdlength = struct.unpack('!HHIH', message[offset:offset + 10])
        offset += 10
        if offset + rdlength > len(message):
            raise ValueError('truncated DNS rdata')
        rdata = message[offset:offset + rdlength]
        parsed = {'name': name, 'type': rtype, 'class': rclass, 'ttl': ttl, 'rdata': rdata}
        if rtype == DNS_TYPE_A and rdlength == 4:
            parsed['address'] = str(ipaddress.IPv4Address(rdata))
        elif rtype == DNS_TYPE_AAAA and rdlength == 16:
            parsed['address'] = str(ipaddress.IPv6Address(rdata))
        elif rtype == DNS_TYPE_PTR:
            target, consumed = decode_dns_name(message, offset)
            if consumed > offset + rdlength:
                raise ValueError('PTR rdata overruns record')
            parsed['target'] = target
        elif rtype == DNS_TYPE_SRV:
            if rdlength < 7:
                raise ValueError('truncated SRV rdata')
            priority, weight, port = struct.unpack('!HHH', rdata[:6])
            target, consumed = decode_dns_name(message, offset + 6)
            if consumed > offset + rdlength:
                raise ValueError('SRV rdata overruns record')
            parsed.update({
                'priority': priority,
                'weight': weight,
                'port': port,
                'target': target,
            })
        records.append(parsed)
        offset += rdlength
    return {
        'id': ident,
        'flags': flags,
        'questions': questions,
        'records': records,
        'rcode': flags & 0x000F,
        'truncated': bool(flags & 0x0200),
    }


def dns_query(nameserver: str, name: str, qtype: int, timeout=None, port=None) -> dict | None:
    timeout = DNS_QUERY_TIMEOUT_SECONDS if timeout is None else float(timeout)
    port = dns_query_port() if port is None else int(port)
    try:
        packet = build_dns_query(name, qtype)
    except ValueError:
        return None
    family = socket.AF_INET6 if ':' in nameserver else socket.AF_INET
    sock = socket.socket(family, socket.SOCK_DGRAM)
    try:
        sock.settimeout(max(0.05, timeout))
        sock.sendto(packet, (nameserver, port))
        data, _addr = sock.recvfrom(4096)
    except OSError:
        return None
    finally:
        sock.close()
    try:
        parsed = parse_dns_message(data)
    except ValueError:
        return None
    if parsed['id'] != struct.unpack('!H', packet[:2])[0]:
        return None
    if parsed['rcode'] != 0 or parsed['truncated']:
        return None
    return parsed


def _dns_records_of_type(parsed: dict | None, rtype: int) -> list[dict]:
    if not parsed:
        return []
    return [record for record in parsed.get('records', []) if record.get('type') == rtype]


def _query_any_nameserver(nameservers, name, qtype, deadline) -> dict | None:
    for nameserver in nameservers:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return None
        parsed = dns_query(nameserver, name, qtype, timeout=min(DNS_QUERY_TIMEOUT_SECONDS, remaining))
        if parsed is not None:
            return parsed
    return None


def resolve_dns_sd_hosts(domain: str, nameservers, deadline=None) -> list[str]:
    """Return SRV target hostnames for `_screentra._tcp.<domain>`."""
    deadline = time.monotonic() + DISCOVERY_BUDGET_SECONDS if deadline is None else deadline
    service = f'{DNS_SD_SERVICE}.{domain.rstrip(".")}'
    hosts = []
    seen = set()
    instances = []
    ptr = _query_any_nameserver(nameservers, service, DNS_TYPE_PTR, deadline)
    for record in _dns_records_of_type(ptr, DNS_TYPE_PTR):
        target = (record.get('target') or '').rstrip('.')
        if target and target not in instances:
            instances.append(target)
    srv_names = list(instances)
    if service not in srv_names:
        srv_names.append(service)
    for srv_name in srv_names:
        srv = _query_any_nameserver(nameservers, srv_name, DNS_TYPE_SRV, deadline)
        for record in _dns_records_of_type(srv, DNS_TYPE_SRV):
            target = (record.get('target') or '').rstrip('.')
            if not target or target == '.' or target in seen:
                continue
            seen.add(target)
            hosts.append(target)
        for record in _dns_records_of_type(srv, DNS_TYPE_A) + _dns_records_of_type(srv, DNS_TYPE_AAAA):
            address = record.get('address')
            if address and address not in seen:
                seen.add(address)
                hosts.append(address)
    return hosts


def _getaddrinfo_ips(host: str, timeout=None) -> list[str]:
    timeout = GETADDRINFO_TIMEOUT_SECONDS if timeout is None else float(timeout)
    parsed_ip = _canonical_ip(host)
    if parsed_ip:
        return [parsed_ip] if _is_announce_unicast_ip(parsed_ip) else []
    result = []
    error = []

    def worker():
        try:
            infos = socket.getaddrinfo(host, None, type=socket.SOCK_DGRAM)
        except OSError as exc:
            error.append(exc)
            return
        for family, _type, _proto, _canon, sockaddr in infos:
            if family not in (socket.AF_INET, socket.AF_INET6) or not sockaddr:
                continue
            address = _canonical_ip(sockaddr[0])
            if address and _is_announce_unicast_ip(address) and address not in result:
                result.append(address)

    thread = threading.Thread(target=worker, daemon=True)
    thread.start()
    thread.join(max(0.05, timeout))
    if thread.is_alive():
        return []
    return result


def resolve_host_to_targets(host: str, port: int, deadline=None) -> list[tuple[str, int]]:
    deadline = time.monotonic() + GETADDRINFO_TIMEOUT_SECONDS if deadline is None else deadline
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        return []
    addresses = _getaddrinfo_ips(host, timeout=min(GETADDRINFO_TIMEOUT_SECONDS, remaining))
    return [(address, port) for address in addresses]


def predictable_hostnames(search_domains) -> list[str]:
    domains = []
    for domain in list(search_domains or []) + [HOME_ARPA_DOMAIN]:
        host = (domain or '').strip().rstrip('.').lower()
        if host and _valid_dns_hostname(host) and host not in domains:
            domains.append(host)
        if len(domains) >= MAX_SEARCH_DOMAINS + 1:
            break
    names = []
    for domain in domains:
        for prefix in PREDICTABLE_HOST_PREFIXES:
            names.append(f'{prefix}.{domain}')
    return names


def _dhcp_lease_paths() -> list[Path]:
    override = os.environ.get('SCREENTRA_DHCP_LEASE_PATHS', '').strip()
    paths = []
    if override:
        for item in override.split(os.pathsep):
            if item.strip():
                paths.append(Path(item.strip()))
        return paths
    for pattern in DHCP_LEASE_GLOBS:
        for match in glob.glob(pattern):
            paths.append(Path(match))
    return paths


def _extract_dhcp_hint_value(text: str) -> str | None:
    if not isinstance(text, str) or 'screentra' not in text.lower():
        return None
    for raw_line in text.splitlines():
        line = raw_line.strip().strip(';')
        if not line or line.startswith('#') or line.startswith('//'):
            continue
        lowered = line.lower()
        if lowered.startswith('option '):
            parts = line.split(None, 2)
            if len(parts) < 3:
                continue
            key = parts[1].strip().lower().replace('_', '-')
            value = parts[2].strip().strip('"').strip("'")
        elif '=' in line:
            key, value = line.split('=', 1)
            key = key.strip().lower().replace('_', '-')
            value = value.strip().strip('"').strip("'")
        else:
            continue
        if key in DHCP_HINT_KEYS or key.replace('-', '_') in {item.replace('-', '_') for item in DHCP_HINT_KEYS}:
            if value:
                return value
        if 'screentra' in key and value:
            return value
    return None


def parse_dhcp_lease_hint(text: str, default_port=None) -> tuple[str, int] | None:
    value = _extract_dhcp_hint_value(text)
    if not value:
        return None
    return parse_announce_target_line(value, default_port=default_port)


def load_dhcp_announce_hint(default_port=None) -> tuple[str, int] | None:
    default_port = announce_port() if default_port is None else int(default_port)
    for path in _dhcp_lease_paths():
        text = _bounded_read_text(path, MAX_DHCP_LEASE_BYTES, follow_symlinks=True)
        if not text:
            continue
        parsed = parse_dhcp_lease_hint(text, default_port=default_port)
        if parsed is not None:
            return parsed
    return None


def _append_resolved_targets(collected, seen, host, port, deadline) -> None:
    if len(collected) >= MAX_UNICAST_TARGETS:
        return
    for item in resolve_host_to_targets(host, port, deadline=deadline):
        if item in seen:
            continue
        seen.add(item)
        collected.append(item)
        if len(collected) >= MAX_UNICAST_TARGETS:
            return


def discover_unicast_announce_targets(install_dir=None, default_port=None, now=None) -> list[tuple[str, int]]:
    """Resolve candidate unicast announce destinations. Hints only; never trusted."""
    default_port = announce_port() if default_port is None else int(default_port)
    deadline = time.monotonic() + DISCOVERY_BUDGET_SECONDS
    collected = []
    seen = set()

    for host, port in load_preseeded_announce_targets(install_dir, default_port=default_port):
        _append_resolved_targets(collected, seen, host, port, deadline)
        if len(collected) >= MAX_UNICAST_TARGETS:
            return collected

    dhcp_hint = load_dhcp_announce_hint(default_port=default_port)
    if dhcp_hint is not None:
        _append_resolved_targets(collected, seen, dhcp_hint[0], dhcp_hint[1], deadline)
        if len(collected) >= MAX_UNICAST_TARGETS:
            return collected

    resolv = load_resolv_conf()
    nameservers = resolv.get('nameservers') or []
    search = list(resolv.get('search') or [])
    dns_sd_domains = list(search)
    if HOME_ARPA_DOMAIN not in dns_sd_domains:
        dns_sd_domains.append(HOME_ARPA_DOMAIN)
    if nameservers:
        for domain in dns_sd_domains[:MAX_SEARCH_DOMAINS + 1]:
            if time.monotonic() >= deadline or len(collected) >= MAX_UNICAST_TARGETS:
                break
            for host in resolve_dns_sd_hosts(domain, nameservers, deadline=deadline):
                _append_resolved_targets(collected, seen, host, default_port, deadline)
                if len(collected) >= MAX_UNICAST_TARGETS:
                    return collected

    for hostname in predictable_hostnames(search):
        if time.monotonic() >= deadline or len(collected) >= MAX_UNICAST_TARGETS:
            break
        _append_resolved_targets(collected, seen, hostname, default_port, deadline)
    return collected[:MAX_UNICAST_TARGETS]


def cached_unicast_announce_targets() -> list[tuple[str, int]]:
    with _UNICAST_CACHE_LOCK:
        return list(_UNICAST_CACHE['targets'])


def refresh_unicast_announce_targets(install_dir=None, now=None, force=False) -> list[tuple[str, int]]:
    now = time.monotonic() if now is None else float(now)
    with _UNICAST_CACHE_LOCK:
        if not force and now < float(_UNICAST_CACHE['expires_at']):
            return list(_UNICAST_CACHE['targets'])
        if _UNICAST_CACHE['refreshing'] and not force:
            return list(_UNICAST_CACHE['targets'])
        _UNICAST_CACHE['refreshing'] = True
    try:
        targets = discover_unicast_announce_targets(install_dir)
    except Exception:
        targets = cached_unicast_announce_targets()
    expires_at = now + target_refresh_seconds()
    with _UNICAST_CACHE_LOCK:
        _UNICAST_CACHE['targets'] = list(targets)
        _UNICAST_CACHE['expires_at'] = expires_at
        _UNICAST_CACHE['refreshing'] = False
        return list(_UNICAST_CACHE['targets'])


def reset_unicast_announce_cache() -> None:
    with _UNICAST_CACHE_LOCK:
        _UNICAST_CACHE['targets'] = []
        _UNICAST_CACHE['expires_at'] = 0.0
        _UNICAST_CACHE['refreshing'] = False


def _ensure_unicast_refresh(install_dir=None) -> None:
    now = time.monotonic()
    with _UNICAST_CACHE_LOCK:
        stale = now >= float(_UNICAST_CACHE['expires_at'])
        refreshing = bool(_UNICAST_CACHE['refreshing'])
        if not stale or refreshing:
            return
        _UNICAST_CACHE['refreshing'] = True

    def worker():
        try:
            targets = discover_unicast_announce_targets(install_dir)
        except Exception:
            targets = cached_unicast_announce_targets()
        with _UNICAST_CACHE_LOCK:
            _UNICAST_CACHE['targets'] = list(targets)
            _UNICAST_CACHE['expires_at'] = time.monotonic() + target_refresh_seconds()
            _UNICAST_CACHE['refreshing'] = False

    thread = threading.Thread(target=worker, daemon=True)
    thread.start()


def _primary_announce_destination() -> tuple[str, int]:
    return announce_target(), announce_port()


def _destination_family(host: str) -> int | None:
    parsed = _parse_ip(host)
    if parsed is None:
        return socket.AF_INET
    if isinstance(parsed, ipaddress.IPv6Address):
        return socket.AF_INET6
    return socket.AF_INET


def _send_udp_datagram(data: bytes, host: str, port: int, sock=None) -> None:
    family = _destination_family(host)
    owns_socket = sock is None or (family == socket.AF_INET6 and sock.family != socket.AF_INET6)
    send_sock = sock
    if owns_socket:
        send_sock = socket.socket(family or socket.AF_INET, socket.SOCK_DGRAM)
        if family == socket.AF_INET:
            send_sock.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
    try:
        send_sock.sendto(data, (host, port))
    finally:
        if owns_socket and send_sock is not None:
            send_sock.close()



def build_announce_payload(install_dir=None, nonce=None) -> dict:
    install_dir = client_install_dir(install_dir)
    _public, fingerprint = ensure_identity_key(install_dir)
    payload = {
        'protocol': ANNOUNCE_PROTOCOL,
        'client_id': read_client_id(install_dir),
        'hostname': socket.gethostname(),
        'adoption_port': adoption_listen_port(),
        'client_version': client_version(),
        'pubkey_fingerprint': fingerprint,
        'nonce': (nonce or secrets.token_hex(NONCE_BYTES)),
    }
    forbidden = {'code', 'adoption_code', 'pairing_code', 'client_auth_token', 'token'}
    if forbidden.intersection(payload):
        raise RuntimeError('refusing to announce a payload that contains a secret field')
    return payload


def send_announcement(install_dir=None, sock=None) -> dict:
    payload = build_announce_payload(install_dir)
    data = json.dumps(payload, separators=(',', ':'), sort_keys=True).encode('utf-8')
    owns_socket = sock is None
    if owns_socket:
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
    sent = set()
    try:
        primary_host, primary_port = _primary_announce_destination()
        sock.sendto(data, (primary_host, primary_port))
        primary_ip = _canonical_ip(primary_host)
        if primary_ip:
            sent.add((primary_ip, primary_port))
        _ensure_unicast_refresh(install_dir)
        for host, port in cached_unicast_announce_targets():
            destination = (host, port)
            if destination in sent:
                continue
            sent.add(destination)
            try:
                if _destination_family(host) == socket.AF_INET:
                    sock.sendto(data, destination)
                else:
                    _send_udp_datagram(data, host, port)
            except OSError:
                continue
    finally:
        if owns_socket:
            sock.close()
    return payload


def _reject_duplicate_json_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('JSON contains duplicate fields')
        result[key] = value
    return result


def parse_json_object(raw: bytes) -> dict:
    payload = json.loads(
        raw.decode('utf-8'),
        object_pairs_hook=_reject_duplicate_json_keys,
        parse_constant=lambda _: (_ for _ in ()).throw(ValueError('non-standard JSON constant')),
    )
    if not isinstance(payload, dict):
        raise ValueError('JSON payload must be an object')
    return payload


def send_frame(conn: socket.socket, payload: bytes) -> None:
    if not payload or len(payload) > FRAME_MAX_BYTES:
        raise ValueError('frame size is invalid')
    conn.sendall(len(payload).to_bytes(4, 'big') + payload)


def recv_exact(conn: socket.socket, size: int) -> bytes:
    chunks = bytearray()
    while len(chunks) < size:
        piece = conn.recv(size - len(chunks))
        if not piece:
            raise ConnectionError('connection closed')
        chunks.extend(piece)
    return bytes(chunks)


def recv_frame(conn: socket.socket) -> bytes:
    header = recv_exact(conn, 4)
    size = int.from_bytes(header, 'big')
    if size < 1 or size > FRAME_MAX_BYTES:
        raise ValueError('frame size is invalid')
    return recv_exact(conn, size)


def send_json(conn: socket.socket, payload: dict) -> None:
    send_frame(conn, json.dumps(payload, separators=(',', ':'), sort_keys=True).encode('utf-8'))


def recv_json(conn: socket.socket) -> dict:
    return parse_json_object(recv_frame(conn))


def send_error(conn: socket.socket, code: str) -> None:
    try:
        send_json(conn, {'type': 'error', 'code': code, 'protocol': ADOPTION_PROTOCOL})
    except OSError:
        pass


class AeadChannel:
    def __init__(self, conn: socket.socket, send_key: bytes, recv_key: bytes, send_dir: int, recv_dir: int):
        self.conn = conn
        self.send_key = send_key
        self.recv_key = recv_key
        self.send_dir = send_dir
        self.recv_dir = recv_dir
        self.send_counter = 0
        self.recv_counter = 0

    def send_json(self, payload: dict) -> None:
        plaintext = json.dumps(payload, separators=(',', ':'), sort_keys=True).encode('utf-8')
        nonce = _aead_nonce(self.send_dir, self.send_counter)
        self.send_counter += 1
        send_frame(self.conn, chacha20_poly1305_encrypt(self.send_key, nonce, plaintext, AEAD_FRAME_AAD))

    def recv_json(self) -> dict:
        frame = recv_frame(self.conn)
        nonce = _aead_nonce(self.recv_dir, self.recv_counter)
        self.recv_counter += 1
        plaintext = chacha20_poly1305_decrypt(self.recv_key, nonce, frame, AEAD_FRAME_AAD)
        return parse_json_object(plaintext)


# --- payload validation and persistence -------------------------------------

def validate_server_url(server):
    parsed = urlparse((server or '').strip())
    if parsed.scheme not in ('https', 'http') or not parsed.hostname:
        raise ValueError('server URL must include an https:// origin')
    if parsed.scheme == 'http' and parsed.hostname not in ('127.0.0.1', 'localhost', '::1'):
        raise ValueError('non-loopback server URLs must use HTTPS')
    if parsed.username or parsed.password or parsed.query or parsed.fragment:
        raise ValueError('server URL must be an origin')
    if parsed.path not in ('', '/'):
        raise ValueError('server URL must be an origin')
    return parsed


def normalize_server_origin(server):
    parsed = validate_server_url(server)
    host = parsed.hostname
    if ':' in host and not host.startswith('['):
        host = f'[{host}]'
    origin = f'{parsed.scheme}://{host}'
    if parsed.port:
        origin = f'{origin}:{parsed.port}'
    return origin


def validate_ca_pem(ca_pem: str, ca_sha256: str) -> bytes:
    if not isinstance(ca_pem, str) or not ca_pem.strip():
        raise ValueError('ca_pem is missing')
    pem = ca_pem.encode('utf-8')
    if len(pem) > MAX_CA_PEM_BYTES:
        raise ValueError('ca_pem is too large')
    if b'-----BEGIN CERTIFICATE-----' not in pem or b'-----END CERTIFICATE-----' not in pem:
        raise ValueError('ca_pem is not a PEM certificate')
    digest = hashlib.sha256(pem).hexdigest()
    if not isinstance(ca_sha256, str) or not hmac.compare_digest(digest, ca_sha256.lower()):
        raise ValueError('ca_sha256 does not match ca_pem')
    try:
        ssl.PEM_cert_to_DER_cert(ca_pem)
        context = ssl.create_default_context()
        context.load_verify_locations(cadata=ca_pem)
    except Exception as exc:
        raise ValueError('ca_pem is not a valid X.509 certificate') from exc
    return pem


def validated_servers_list(raw):
    if not isinstance(raw, list) or not raw or len(raw) > MAX_SERVERS_LIST:
        return None
    servers = []
    seen = set()
    for item in raw:
        if not isinstance(item, str):
            return None
        origin = normalize_server_origin(item)
        if origin not in seen:
            seen.add(origin)
            servers.append(origin)
    return servers or None


def _optional_label(value, name: str) -> str | None:
    if value is None:
        return None
    if not isinstance(value, str):
        raise ValueError(f'{name} must be a string')
    text = value.strip()
    if not text:
        return None
    if len(text) > MAX_SITE_TAG_CHARS or any(ord(char) < 32 or ord(char) == 127 for char in text):
        raise ValueError(f'{name} is invalid')
    return text


def validate_adoption_payload(payload: dict) -> dict:
    if not isinstance(payload, dict):
        raise ValueError('adoption payload must be an object')
    server_url = normalize_server_origin(payload.get('server_url'))
    ca_pem = payload.get('ca_pem')
    ca_sha256 = payload.get('ca_sha256')
    pem = validate_ca_pem(ca_pem, ca_sha256)
    servers = None
    if 'servers' in payload and payload.get('servers') is not None:
        servers = validated_servers_list(payload.get('servers'))
        if servers is None:
            raise ValueError('servers list is invalid')
        if server_url not in servers:
            servers = [server_url] + [item for item in servers if item != server_url]
    if not servers:
        servers = [server_url]
    return {
        'server_url': server_url,
        'ca_pem': pem,
        'ca_sha256': hashlib.sha256(pem).hexdigest(),
        'servers': servers,
        'site': _optional_label(payload.get('site'), 'site'),
        'building': _optional_label(payload.get('building'), 'building'),
    }


def apply_adoption_payload(install_dir, payload: dict) -> str:
    validated = validate_adoption_payload(payload)
    install_dir = client_install_dir(install_dir)
    _atomic_write_bytes(ca_file_path(install_dir), validated['ca_pem'], CA_MODE)
    servers = validated['servers'] or [validated['server_url']]
    body = json.dumps({'servers': servers}, indent=2) + '\n'
    _atomic_write_bytes(servers_json_path(install_dir), body.encode('utf-8'), STATE_MODE)
    if validated['site']:
        _atomic_write_bytes(install_dir / 'site', (validated['site'] + '\n').encode('utf-8'), STATE_MODE)
    if validated['building']:
        _atomic_write_bytes(install_dir / 'building', (validated['building'] + '\n').encode('utf-8'), STATE_MODE)
    current = validated['server_url']
    if current not in servers:
        current = servers[0]
    _atomic_write_bytes(
        server_file_path(install_dir),
        (current + '\n').encode('utf-8'),
        STATE_MODE,
    )
    mark_adopted(install_dir)
    return validated['server_url']


# --- TCP adoption session ---------------------------------------------------

def _hex_bytes(value, size: int, name: str) -> bytes:
    if not isinstance(value, str) or len(value) != size * 2:
        raise ValueError(f'{name} is invalid')
    try:
        raw = bytes.fromhex(value)
    except ValueError as exc:
        raise ValueError(f'{name} is invalid') from exc
    if len(raw) != size:
        raise ValueError(f'{name} is invalid')
    return raw


def handle_adoption_session(conn: socket.socket, install_dir=None, now=None) -> bool:
    """Run one PAKE adoption session. Return True when adoption succeeds."""
    install_dir = client_install_dir(install_dir)
    conn.settimeout(HANDSHAKE_TIMEOUT_SECONDS)
    if is_adopted(install_dir):
        send_error(conn, 'already_adopted')
        return False
    state = ensure_adoption_code(install_dir, now=now)
    if state is None:
        send_error(conn, 'already_adopted')
        return False
    if adoption_paused(state, now=now):
        send_error(conn, 'paused')
        return False
    hello = recv_json(conn)
    if hello.get('type') != 'hello' or hello.get('protocol') != ADOPTION_PROTOCOL:
        send_error(conn, 'protocol_error')
        return False
    nonce_a = _hex_bytes(hello.get('nonce'), NONCE_BYTES, 'nonce')
    share_a = _hex_bytes(hello.get('spake_share'), SPAKE_SHARE_BYTES, 'spake_share')
    client_id = read_client_id(install_dir)
    public, fingerprint = ensure_identity_key(install_dir)
    nonce_b = secrets.token_bytes(NONCE_BYTES)
    aad = adoption_aad(nonce_a, nonce_b, client_id, fingerprint)
    party = Spake2Party('B', state['code'], SPAKE_A_IDENTITY, client_id.encode('utf-8'), aad)
    try:
        party.finish(share_a)
    except ValueError:
        send_error(conn, 'bad_share')
        return False
    send_json(conn, {
        'type': 'hello',
        'protocol': ADOPTION_PROTOCOL,
        'nonce': nonce_b.hex(),
        'client_id': client_id,
        'pubkey': public.hex(),
        'pubkey_fingerprint': fingerprint,
        'spake_share': party.share.hex(),
    })
    confirm = recv_json(conn)
    if confirm.get('type') != 'confirm':
        send_error(conn, 'protocol_error')
        return False
    try:
        mac_a = _hex_bytes(confirm.get('mac'), CONFIRM_MAC_BYTES, 'mac')
    except ValueError:
        record_failed_attempt(install_dir, now=now)
        send_error(conn, 'confirm_failed')
        return False
    if not party.verify_peer_confirmation(mac_a):
        record_failed_attempt(install_dir, now=now)
        send_error(conn, 'confirm_failed')
        return False
    send_json(conn, {
        'type': 'confirm',
        'protocol': ADOPTION_PROTOCOL,
        'mac': party.confirmation_mac().hex(),
    })
    key_ab, key_ba = party.session_keys()
    channel = AeadChannel(conn, key_ba, key_ab, DIR_PLAYER_TO_ADOPTER, DIR_ADOPTER_TO_PLAYER)
    conn.settimeout(PAYLOAD_TIMEOUT_SECONDS)
    try:
        payload = channel.recv_json()
    except Exception:
        channel.send_json({'ok': False, 'error': 'invalid_payload'})
        return False
    try:
        apply_adoption_payload(install_dir, payload)
    except ValueError as exc:
        message = str(exc)
        if 'ca_sha256' in message:
            code = 'ca_mismatch'
        elif 'ca_pem' in message or 'certificate' in message:
            code = 'invalid_ca'
        elif 'server' in message or 'URL' in message or 'HTTPS' in message:
            code = 'invalid_url'
        else:
            code = 'invalid_payload'
        channel.send_json({'ok': False, 'error': code})
        return False
    channel.send_json({'ok': True, 'client_id': client_id})
    return True


class AdoptionService:
    def __init__(self, install_dir=None):
        self.install_dir = client_install_dir(install_dir)
        self._stop = threading.Event()
        self._session_lock = threading.Lock()
        self._session_active = False
        self._listener = None
        self.bound_port = None
        self.last_announce = None

    def stop(self) -> None:
        self._stop.set()
        listener = self._listener
        if listener is not None:
            try:
                listener.close()
            except OSError:
                pass

    def _open_listener(self):
        host = adoption_bind_host()
        port = adoption_listen_port()
        listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        listener.bind((host, port))
        listener.listen(LISTEN_BACKLOG)
        listener.settimeout(0.5)
        self._listener = listener
        self.bound_port = listener.getsockname()[1]
        return listener

    def _close_listener(self) -> None:
        listener = self._listener
        self._listener = None
        if listener is not None:
            try:
                listener.close()
            except OSError:
                pass
        self.bound_port = None

    def _reject_busy(self, conn: socket.socket) -> None:
        try:
            conn.settimeout(HANDSHAKE_TIMEOUT_SECONDS)
            send_error(conn, 'busy')
        except OSError:
            pass
        finally:
            try:
                conn.close()
            except OSError:
                pass

    def _serve_connection(self, conn: socket.socket) -> None:
        adopted = False
        try:
            adopted = handle_adoption_session(conn, self.install_dir)
        except Exception:
            try:
                send_error(conn, 'protocol_error')
            except Exception:
                pass
        finally:
            with self._session_lock:
                self._session_active = False
            try:
                conn.close()
            except OSError:
                pass
        if adopted or is_adopted(self.install_dir):
            self._close_listener()

    def run(self, once=False) -> int:
        next_announce = 0.0
        while not self._stop.is_set():
            if is_adopted(self.install_dir):
                clear_adoption_state(self.install_dir)
                self._close_listener()
                if once:
                    return 0
                self._stop.wait(ADOPTED_IDLE_POLL_SECONDS)
                continue
            ensure_adoption_code(self.install_dir)
            if is_adopted(self.install_dir):
                continue
            if self._listener is None:
                try:
                    self._open_listener()
                except OSError:
                    if once:
                        return 1
                    self._stop.wait(DEFAULT_POLL_SECONDS)
                    continue
            now = time.monotonic()
            if now >= next_announce:
                try:
                    self.last_announce = send_announcement(self.install_dir)
                except OSError:
                    pass
                next_announce = now + announce_interval()
            try:
                conn, _addr = self._listener.accept()
            except socket.timeout:
                if once:
                    return 0
                continue
            except OSError:
                if self._stop.is_set() or is_adopted(self.install_dir):
                    self._close_listener()
                    continue
                if once:
                    return 1
                continue
            with self._session_lock:
                busy = self._session_active
                if not busy:
                    self._session_active = True
            if busy:
                self._reject_busy(conn)
                continue
            worker = threading.Thread(target=self._serve_connection, args=(conn,), daemon=True)
            worker.start()
            if once:
                worker.join(timeout=HANDSHAKE_TIMEOUT_SECONDS + PAYLOAD_TIMEOUT_SECONDS + 2)
                return 0
        self._close_listener()
        return 0


def run_once(install_dir=None, now=None) -> dict | None:
    return ensure_adoption_code(install_dir, now=now)


def run_loop(install_dir=None, poll_seconds=DEFAULT_POLL_SECONDS, once=False, network=True) -> int:
    install_dir = client_install_dir(install_dir)
    if once or not network:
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
    service = AdoptionService(install_dir)
    return service.run(once=False)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description='Manage unadopted client announcements and PAKE adoption')
    parser.add_argument('--install-dir', default=None)
    parser.add_argument('--once', action='store_true')
    parser.add_argument('--poll-seconds', type=float, default=DEFAULT_POLL_SECONDS)
    parser.add_argument('--print-code', action='store_true')
    parser.add_argument('--no-network', action='store_true')
    args = parser.parse_args(argv)
    install_dir = client_install_dir(args.install_dir)
    if args.print_code:
        code = current_adoption_code(install_dir)
        if code:
            print(code)
            return 0
        return 1
    return run_loop(
        install_dir,
        poll_seconds=args.poll_seconds,
        once=args.once,
        network=not args.no_network,
    )


if __name__ == '__main__':
    raise SystemExit(main())
