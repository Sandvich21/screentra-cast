# Client adoption protocol v1

This document is the wire specification for Zero-IP client discovery and
adoption. A Rust adopter (the Screentra Cast server) MUST implement the
matching client side of this protocol exactly. The player implementation
lives in `player-client/scripts/screentra-client-adoption.py`.

The player installer guarantees CPython 3 and OpenSSL. It does **not**
install `cryptography`, PyNaCl, or any other third-party crypto package.
The Python player therefore implements the primitives below with the
standard library only. An adopter may use any library that produces the
same bytes.

## 1. Roles and transports

| Role | Who | SPAKE2 party | TCP role |
| --- | --- | --- | --- |
| Player | Unadopted player client | B | TCP server on the adoption port |
| Adopter | Screentra Cast server | A | TCP client that connects to the player |

- UDP announcements go to `255.255.255.255:3911` by default.
- The same announcement datagram is also sent as unicast UDP to
  discovered candidate server addresses on port `3911` (or the
  configured discovery port). See §11.
- The adoption handshake uses TCP port `3912` by default.
- Both ports are configurable (`SCREENTRA_DISCOVERY_PORT`,
  `SCREENTRA_ADOPTION_PORT`).
- The player serves **only** this adoption protocol on the TCP port. It
  never serves renderer, admin, or HTTP routes there.
- The player accepts **at most one** adoption session at a time.
- The player stops announcing and closes the TCP listener as soon as a
  `server` file exists or adoption succeeds.

The 6-digit adoption code and the `client-auth-token` MUST NOT appear in
UDP announcements or in the adoption success response.

## 2. UDP announcement `SCREENTRA_CLIENT_ANNOUNCE_V1`

While unadopted, the player broadcasts one UTF-8 JSON datagram every
`SCREENTRA_ANNOUNCE_INTERVAL` seconds (default `5`, allowed range
`0.2`–`60`) and sends that same datagram as unicast to each current
candidate server address. The datagram is a single JSON object with
**exactly** these fields:

```json
{
  "protocol": "SCREENTRA_CLIENT_ANNOUNCE_V1",
  "client_id": "ripley-<machine-id>",
  "hostname": "display-01",
  "adoption_port": 3912,
  "client_version": "0.1.22-rc.24",
  "pubkey_fingerprint": "<64 lowercase hex chars>",
  "nonce": "<32 lowercase hex chars>"
}
```

| Field | Type | Rules |
| --- | --- | --- |
| `protocol` | string | Must equal `SCREENTRA_CLIENT_ANNOUNCE_V1` |
| `client_id` | string | Player client id, 1–256 chars |
| `hostname` | string | `gethostname()` of the player |
| `adoption_port` | integer | TCP port the adopter must connect to |
| `client_version` | string | Player version, or `unknown` |
| `pubkey_fingerprint` | string | Lowercase hex SHA-256 of the player's 32-byte Ed25519 identity public key |
| `nonce` | string | 16 random bytes, lowercase hex, fresh per announcement |

The identity key is generated once and stored as a 32-byte seed in
`$INSTALL_DIR/adoption-identity.key` (mode `0600`). The public key is
the RFC 8032 Ed25519 public key derived from that seed. The fingerprint
is `SHA-256(public_key)` as lowercase hex.

Announcements are unauthenticated hints. Authenticity comes from the
PAKE handshake and the code shown on the player's screen.

## 3. TCP framing

Every TCP message is length-prefixed:

```
uint32be length || payload
```

- `length` is the payload size in bytes, **not** including the 4-byte
  header.
- `1 <= length <= 65536`. Any other value MUST abort the session.
- Handshake payloads are UTF-8 JSON objects.
- After key confirmation, payloads are ChaCha20-Poly1305 ciphertexts
  (ciphertext || 16-byte tag).
- JSON parsers MUST reject duplicate object keys and non-standard
  constants (`NaN`, `Infinity`).
- Handshake reads and writes MUST time out after 5 seconds.
- Encrypted payload reads and writes MUST time out after 10 seconds.

If a second TCP connection arrives while a session is active, the player
sends a plaintext error frame `{"type":"error","code":"busy","protocol":"SCREENTRA_CLIENT_ADOPTION_V1"}`
and closes the new connection. The active session is left untouched.

## 4. Handshake overview

```
Adopter (A)                         Player (B)
    |  hello {nonce_A, pA}              |
    |---------------------------------->|
    |  hello {nonce_B, client_id,       |
    |         pubkey, fingerprint, pB}  |
    |<----------------------------------|
    |  confirm {mac_A}                  |
    |---------------------------------->|
    |  confirm {mac_B}                  |
    |<----------------------------------|
    |  AEAD adoption payload            |
    |---------------------------------->|
    |  AEAD {ok:true, client_id}        |
    |<----------------------------------|
```

SPAKE2 party A is the adopter because it speaks first on the TCP
connection. Party B is the player.

## 5. SPAKE2 ciphersuite

Ciphersuite: **SPAKE2-edwards25519-SHA256-HKDF-HMAC** as specified in
RFC 9382.

| Parameter | Value |
| --- | --- |
| Group | edwards25519 (RFC 8032) |
| Point encoding | 32-byte compressed Edwards encoding (RFC 8032) |
| Hash | SHA-256 |
| KDF | HKDF-SHA256 (RFC 5869) |
| MAC | HMAC-SHA256, full 32-byte output |
| Cofactor `h` | 8 |
| Field prime `p` | `2^255 - 19` |
| Subgroup order `L` | `2^252 + 27742317777372353535851937790883648493` |
| Base point | RFC 8032 Ed25519 base point, encoding `58666666...6666` |

RFC 9382 constants for edwards25519 (compressed encodings):

```
M = d048032c6ea0b6d697ddc2e86bda85a33adac920f1bf18e1b0c6d166a5cecdaf
N = d3bfb518f44f3430f29d0c92af503865a1ed3281dc69b35dd868ba85f886c4ab
```

Identities:

- `A = ASCII "screentra-cast-adopter"`
- `B = UTF-8 client_id` of the player

### 5.1 Password scalar `w`

The adoption code is the 6 ASCII digits shown on the player screen,
with no separators or whitespace.

```
w = OS2IP_LE(SHA-512("screentra-cast-adoption-w-v1\0" || code_ascii)) mod L
```

`OS2IP_LE` interprets the 64-byte digest as a little-endian integer.
`w = 0` MUST be rejected. In the transcript, `w` is encoded as a
**32-byte big-endian** integer (`I2OSP-32-BE(w)`).

### 5.2 SPAKE2 computation

Scalars `x` (party A) and `y` (party B) MUST be chosen uniformly from
`{1, ..., L-1}` with rejection sampling. They MUST NOT be reused.

```
pA = x*P + w*M     # A sends pA
pB = y*P + w*N     # B sends pB
```

Each side MUST decode the peer share as a canonical edwards25519 point,
reject the identity, and reject any point that is not in the
prime-order subgroup (`[L]Q != identity`).

```
A: K = 8 * x * (pB - w*N)
B: K = 8 * y * (pA - w*M)
```

If `K` is the identity, abort.

### 5.3 Transcript

`len(S)` is the length of `S` as an **8-byte little-endian** integer
(RFC 9382).

```
TT = len(A) || A
  || len(B) || B
  || len(pA) || pA
  || len(pB) || pB
  || len(K) || K
  || len(w) || w
```

`K` is the 32-byte compressed encoding of the shared point. `w` is the
32-byte big-endian encoding from §5.1. For this protocol,
`len(pA) = len(pB) = len(K) = len(w) = 32`.

### 5.4 Key schedule and confirmation

```
Hash(TT) = Ke || Ka          # 16 bytes each
KcA || KcB = HKDF-SHA256(
    IKM  = Ka,
    salt = empty,            # HKDF-Extract then uses a zero salt of HashLen
    info = "ConfirmationKeys" || AAD,
    L    = 32
)
```

HKDF with empty salt follows RFC 5869: Extract uses a salt of 32 zero
bytes.

Associated data `AAD` binds the handshake to the announcement identity
and both hello nonces:

```
AAD = "SCREENTRA_CLIENT_ADOPTION_V1"
   || 0x00
   || nonce_A          # 16 raw bytes
   || nonce_B          # 16 raw bytes
   || UTF-8(client_id)
   || 0x00
   || ASCII(pubkey_fingerprint)
```

Confirmation MACs are **not** truncated:

```
mac_A = HMAC-SHA256(KcA, TT)    # 32 bytes
mac_B = HMAC-SHA256(KcB, TT)    # 32 bytes
```

A wrong adoption code makes these MACs fail. The player then increments
the failed-attempt counter. After 5 failed confirmations the player
rotates the 6-digit code, resets the counter, and pauses new adoption
sessions. The first lockout lasts 60 seconds; each later lockout doubles
the pause up to 15 minutes. Codes also expire after 15 minutes.

The player MUST NOT consider the handshake complete until `mac_A`
verifies. The adopter MUST NOT consider the handshake complete until
`mac_B` verifies.

## 6. Handshake JSON messages

Hex fields are lowercase.

### 6.1 Adopter hello (A → B)

```json
{
  "type": "hello",
  "protocol": "SCREENTRA_CLIENT_ADOPTION_V1",
  "nonce": "<32 hex chars, 16 bytes>",
  "spake_share": "<64 hex chars, 32-byte pA>"
}
```

### 6.2 Player hello (B → A)

```json
{
  "type": "hello",
  "protocol": "SCREENTRA_CLIENT_ADOPTION_V1",
  "nonce": "<32 hex chars, 16 bytes>",
  "client_id": "ripley-...",
  "pubkey": "<64 hex chars, 32-byte Ed25519 public key>",
  "pubkey_fingerprint": "<64 hex chars>",
  "spake_share": "<64 hex chars, 32-byte pB>"
}
```

The adopter MUST check that `pubkey_fingerprint` equals
`SHA-256(decode_hex(pubkey))` and, when the player was discovered by
UDP, that it matches the announcement.

### 6.3 Confirmation

```json
{ "type": "confirm", "protocol": "SCREENTRA_CLIENT_ADOPTION_V1", "mac": "<64 hex chars>" }
```

The adopter sends `mac_A` first. The player replies with `mac_B` only
after `mac_A` verifies.

### 6.4 Plaintext errors

Before the AEAD channel is up, failures use:

```json
{ "type": "error", "protocol": "SCREENTRA_CLIENT_ADOPTION_V1", "code": "<code>" }
```

| `code` | Meaning |
| --- | --- |
| `busy` | Another adoption session is already active |
| `paused` | Adoption is paused after repeated failures |
| `already_adopted` | A `server` file is already present |
| `protocol_error` | Framing, JSON, type, or field error |
| `bad_share` | Peer SPAKE2 share failed group checks |
| `confirm_failed` | Key confirmation failed (wrong code or tampering) |

## 7. AEAD channel

After both confirmation MACs verify, both sides derive directional
ChaCha20-Poly1305 keys (RFC 8439):

```
OKM = HKDF-SHA256(
    IKM  = SHA-256(TT),
    salt = empty,
    info = "screentra-adoption-keys-v1",
    L    = 64
)
key_A_to_B = OKM[0:32]
key_B_to_A = OKM[32:64]
```

Each direction has its own 64-bit counter starting at 0. The 12-byte
nonce is:

```
nonce = uint32be(direction) || uint64be(counter)
direction 1 = adopter → player
direction 2 = player → adopter
```

AEAD associated data is the ASCII bytes `SCREENTRA_CLIENT_ADOPTION_V1`.
The TCP frame payload is `ciphertext || tag`. Counters increment by 1
after every successful encrypt or decrypt. A tag failure MUST abort the
session.

## 8. Adoption payload (adopter → player)

The first adopter-to-player AEAD message is a JSON object:

```json
{
  "server_url": "https://screentra-cast.home.arpa:3000",
  "ca_pem": "-----BEGIN CERTIFICATE-----\n...\n-----END CERTIFICATE-----\n",
  "ca_sha256": "<64 lowercase hex chars>",
  "servers": ["https://screentra-cast.home.arpa:3000"],
  "site": "optional",
  "building": "optional"
}
```

A current adopter always sends `servers`. `site` and `building` are
optional. Older adopters may omit all three; the player then treats
`servers` as `[server_url]`. Unknown fields MUST be ignored.

The adopter builds `servers` from the SAN-aware primary `server_url`
plus any cluster or failover origins. A compiled-in `ClusterHooks`
implementation may replace that ordered list for the
`(client_id, site, building)` context. When no extra servers are
configured the list is `[server_url]`.

`POST /api/clients/discovered/{client_id}/adopt` accepts optional
`site` and `building` with the same normalization as
`PATCH /api/clients/{id}/site-tags`: trim, treat blank as unset, reject
control characters, and reject values longer than 64 characters. Those
tags are stored on the pending adoption record. The player's first
authenticated `POST /api/clients/register` writes `clients.site` and
`clients.building` and auto-enrolls the client. Later check-ins keep
refreshing `servers[]` through `ClusterHooks::on_checkin_response`.
A register `site` hint still fills `clients.site` only when that column
is NULL, so the admin-assigned adoption tag is never overwritten.

Validation rules:

1. `server_url` and every `servers[]` entry MUST pass the player
   `validate_server_url` rules: scheme `https`, or `http` only for
   `127.0.0.1`, `localhost`, or `::1`; a hostname is required; userinfo,
   query, fragment, and non-root paths are rejected. Values are stored
   as canonical origins (`scheme://host[:port]`).
2. `ca_pem` MUST be a PEM X.509 certificate (`BEGIN CERTIFICATE` /
   `END CERTIFICATE`) that OpenSSL/CPython can parse, at most 64 KiB.
3. `ca_sha256` MUST equal lowercase hex `SHA-256(UTF-8 bytes of ca_pem)`.
4. If `servers` is present it MUST be a non-empty list of at most 16
   valid origins. If `server_url` is missing from the list, the player
   prepends it.
5. `site` and `building`, when present, MUST be strings of at most 64
   characters after trimming, with no control characters.

On success the player atomically writes:

- `$INSTALL_DIR/screentra-cast-signage-ca.crt` (mode `0644`)
- `$INSTALL_DIR/servers.json` as `{"servers":[...]}` (mode `0600`),
  matching the schema `screentra-player-heartbeat.py` reads after
  check-in
- `$INSTALL_DIR/site` and `$INSTALL_DIR/building` when those optional
  labels are present
- `$INSTALL_DIR/server` containing `server_url` (the first `servers[]`
  entry when the adopter puts the primary first) and a trailing newline
  (mode `0600`), written last so the heartbeat cannot start before the
  CA is in place

It then deletes `$INSTALL_DIR/adoption-state.json`.

On validation failure the player MUST NOT write those files and MUST
reply with an encrypted error.

## 9. Adoption result (player → adopter)

Success:

```json
{ "ok": true, "client_id": "ripley-..." }
```

Failure after the AEAD channel is up:

```json
{ "ok": false, "error": "<code>" }
```

| `error` | Meaning |
| --- | --- |
| `ca_mismatch` | `sha256(ca_pem) != ca_sha256` |
| `invalid_ca` | `ca_pem` is missing or not a valid PEM X.509 certificate |
| `invalid_url` | `server_url` or a `servers[]` entry failed URL policy |
| `invalid_payload` | Payload was not authenticated JSON or failed another check |

The success response MUST NOT include `client-auth-token`. The player
sends that token only later, over HTTPS to the pinned server, during
normal registration.

After a successful response the player stops UDP announcements and
closes TCP port 3912.

## 10. Security notes for implementers

- A passive or active attacker who does not know the 6-digit code cannot
  test codes offline: SPAKE2 transcripts do not reveal a password
  verifier.
- Online guesses are limited by the 5-attempt rotation and pause.
- The adopter pins only the CA delivered inside the authenticated
  channel.
- Re-adoption requires a local reset (removing the `server` file). An
  already adopted player ignores announcements and adoption sessions.
- Unicast discovery hints (DNS, DHCP, preseeded files, predictable
  hostnames) are announce destinations only. The player MUST NOT write
  a `server` file or pin a CA from those hints. Trust begins only after
  a successful PAKE adoption.

## 11. Cross-VLAN and VPN unicast discovery

Same-LAN UDP broadcast to `255.255.255.255:3911` remains the default
discovery path and is unchanged. Manual URL entry (`SCREENTRA_SERVER_URL`
or the installer prompt) is also unchanged. Adoption itself stays
**server-initiated**: the adopter connects to the player on TCP `3912`.
The player never offers a client-initiated HTTPS adoption endpoint.

Broadcast does not cross most VLAN or VPN boundaries. While unadopted,
the player therefore also sends `SCREENTRA_CLIENT_ANNOUNCE_V1` as
unicast UDP to candidate server addresses. Those addresses are hints
used only as datagram destinations.

The player refreshes candidate targets about every 60 seconds
(`SCREENTRA_TARGET_REFRESH_SECONDS`), deduplicates resolved
`(ip, port)` pairs, and sends to at most 16 unicast destinations per
cycle. Resolution uses the CPython standard library only.

### 11.1 Preseeded announce targets

The player reads, in order:

1. `SCREENTRA_ANNOUNCE_TARGETS` (optional override; comma or newline
   separated)
2. `/etc/screentra-cast/announce-targets`
3. `$INSTALL_DIR/announce-targets`

Each file has one target per line. Blank lines and `#` comments are
ignored. A target may be:

- an IPv4 or IPv6 address
- a hostname
- `host:port` or `[ipv6]:port`
- an `http://` or `https://` URL, from which only the host is used

The UDP destination port defaults to `3911` (or
`SCREENTRA_DISCOVERY_PORT`). A URL port is the server's HTTPS port and
is **not** used as the announce port.

### 11.2 DNS-SD through unicast DNS

The player reads `search`, `domain`, and `nameserver` directives from
`/etc/resolv.conf` and queries `_screentra._tcp.<domain>` with
stdlib UDP DNS:

1. PTR lookup for service instances, then SRV for each instance
2. Direct SRV lookup for `_screentra._tcp.<domain>`

SRV target hostnames are resolved to candidate IPs. The SRV port is
ignored for announcements; datagrams still go to UDP `3911` (or the
configured discovery port). Queries use tight timeouts and add no
extra targets when DNS is unavailable.

Site operators who want this path SHOULD publish:

```
_screentra._tcp.<domain>.  PTR  Screentra Cast._screentra._tcp.<domain>.
Screentra Cast._screentra._tcp.<domain>.  SRV  0 0 3000 screentra.<domain>.
screentra.<domain>.  A/AAAA  <server-address>
```

### 11.3 Predictable hostnames

For each resolv.conf search domain, and for `home.arpa`, the player
resolves `screentra.<domain>` and `screentra-cast.<domain>` with
`socket.getaddrinfo`. Resolved addresses become unicast UDP `3911`
announce targets.

### 11.4 Optional DHCP lease hint

If a readable Linux DHCP lease file contains a site-local Screentra
server hint, the player uses that host as an additional announce
target. Checked locations include systemd-networkd, dhclient,
NetworkManager, and dhcpcd lease paths. Missing or unreadable files
are ignored.

Recognized hint keys include `screentra-server`,
`screentra-cast-server`, and `screentra-server-url`. The value may be
an IP address, hostname, `host:port`, or HTTP(S) URL.

### 11.5 Routed firewall rules

Cross-VLAN and VPN adoption needs both directions forwarded:

| Direction | Protocol | Port | Purpose |
| --- | --- | --- | --- |
| Player → server | UDP | 3911 | `SCREENTRA_CLIENT_ANNOUNCE_V1` unicast announcements |
| Server → player | TCP | 3912 | Server-initiated PAKE adoption handshake |

Same-LAN deployments still need the existing broadcast path
(UDP `3911`) on the local segment. After adoption, the player talks to
the server over HTTPS as before.
