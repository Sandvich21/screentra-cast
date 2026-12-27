//! Server-side SPAKE2 adopter for Zero-IP client adoption.
//!
//! Speaks `SCREENTRA_CLIENT_ADOPTION_V1` as party A over TCP, matching
//! `docs/protocol/client-adoption-v1.md` and the Python player listener.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use curve25519_dalek::constants::ED25519_BASEPOINT_POINT;
use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::IsIdentity;
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand_core::{OsRng, RngCore};
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256, Sha512};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use x509_parser::prelude::*;

pub const ADOPTION_PROTOCOL: &str = "SCREENTRA_CLIENT_ADOPTION_V1";
pub const SPAKE_A_IDENTITY: &[u8] = b"screentra-cast-adopter";
pub const FRAME_MAX_BYTES: usize = 65536;
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
pub const PAYLOAD_TIMEOUT: Duration = Duration::from_secs(10);
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const PENDING_ADOPTION_TTL: Duration = Duration::from_secs(15 * 60);
pub const ADOPT_RATE_LIMIT: u32 = 10;
pub const ADOPT_RATE_WINDOW: Duration = Duration::from_secs(10 * 60);
pub const MAX_ADOPTION_SERVERS: usize = 16;

const W_HASH_PREFIX: &[u8] = b"screentra-cast-adoption-w-v1\0";
const AEAD_INFO: &[u8] = b"screentra-adoption-keys-v1";
const AEAD_FRAME_AAD: &[u8] = b"SCREENTRA_CLIENT_ADOPTION_V1";
const DIR_ADOPTER_TO_PLAYER: u32 = 1;
const DIR_PLAYER_TO_ADOPTER: u32 = 2;
const NONCE_BYTES: usize = 16;
const SHARE_BYTES: usize = 32;
const MAC_BYTES: usize = 32;
const MAX_CA_PEM_BYTES: usize = 64 * 1024;
const M_HEX: &str = "d048032c6ea0b6d697ddc2e86bda85a33adac920f1bf18e1b0c6d166a5cecdaf";
const N_HEX: &str = "d3bfb518f44f3430f29d0c92af503865a1ed3281dc69b35dd868ba85f886c4ab";

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdoptionError {
    InvalidCode,
    Unreachable(String),
    Protocol(String),
    Busy,
    Paused,
    AlreadyAdopted,
    ConfirmFailed,
    BadShare,
    InvalidPayload(String),
    ClientIdMismatch,
    FingerprintMismatch,
    NoServerUrl,
    MissingCa,
}

impl AdoptionError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidCode => "invalid_code",
            Self::Unreachable(_) => "unreachable",
            Self::Protocol(_) => "protocol_error",
            Self::Busy => "busy",
            Self::Paused => "locked_out",
            Self::AlreadyAdopted => "already_adopted",
            Self::ConfirmFailed => "confirm_failed",
            Self::BadShare => "bad_share",
            Self::InvalidPayload(_) => "invalid_payload",
            Self::ClientIdMismatch => "client_id_mismatch",
            Self::FingerprintMismatch => "fingerprint_mismatch",
            Self::NoServerUrl => "no_server_url",
            Self::MissingCa => "missing_ca",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::InvalidCode => "pairing code must be 6 digits".to_string(),
            Self::Unreachable(detail) => format!("player is unreachable: {detail}"),
            Self::Protocol(detail) => format!("adoption protocol error: {detail}"),
            Self::Busy => "player is busy with another adoption session".to_string(),
            Self::Paused => "player adoption is locked out after repeated failures".to_string(),
            Self::AlreadyAdopted => "player is already adopted".to_string(),
            Self::ConfirmFailed => "wrong pairing code or key confirmation failed".to_string(),
            Self::BadShare => "player SPAKE2 share failed group checks".to_string(),
            Self::InvalidPayload(detail) => {
                format!("player rejected the adoption payload: {detail}")
            }
            Self::ClientIdMismatch => {
                "player client_id did not match the discovered client".to_string()
            }
            Self::FingerprintMismatch => {
                "player identity fingerprint did not match the announcement".to_string()
            }
            Self::NoServerUrl => {
                "no server URL matches the TLS certificate subjectAltName list".to_string()
            }
            Self::MissingCa => "Local CA certificate is required for adoption".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AdoptionTarget {
    pub client_id: String,
    pub ip: IpAddr,
    pub adoption_port: u16,
    pub pubkey_fingerprint: String,
}

#[derive(Debug, Clone)]
pub struct AdoptionPayload {
    pub server_url: String,
    pub ca_pem: String,
    pub ca_sha256: String,
    pub servers: Vec<String>,
    pub site: Option<String>,
    pub building: Option<String>,
}

/// Tags chosen in the Adopt dialog and held until the player's first check-in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PendingAdoption {
    pub site: Option<String>,
    pub building: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AdoptionSuccess {
    pub client_id: String,
}

#[derive(Debug, Clone, Default)]
pub struct AdoptionServerConfig {
    pub tls_enabled: bool,
    pub web_port: u16,
    pub hostname: String,
    pub cert_pem: Option<String>,
    pub ca_pem: Option<String>,
    pub public_url: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CertificateSans {
    pub dns_names: Vec<String>,
    pub ip_addrs: Vec<IpAddr>,
}

#[derive(Debug, Clone)]
struct PendingAdoptionRecord {
    recorded: Instant,
    tags: PendingAdoption,
}

/// In-memory pending server-initiated adoptions, keyed by client_id.
#[derive(Debug, Default)]
pub struct PendingAdoptions {
    inner: Mutex<HashMap<String, PendingAdoptionRecord>>,
}

impl PendingAdoptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_with_tags(&self, client_id: &str, tags: PendingAdoption) {
        self.record_at_with_tags(client_id, Instant::now(), tags);
    }

    #[cfg(test)]
    pub fn record_at(&self, client_id: &str, now: Instant) {
        self.record_at_with_tags(client_id, now, PendingAdoption::default());
    }

    pub fn record_at_with_tags(&self, client_id: &str, now: Instant, tags: PendingAdoption) {
        let mut table = self.lock();
        evict_pending_locked(&mut table, now);
        table.insert(
            client_id.to_string(),
            PendingAdoptionRecord {
                recorded: now,
                tags,
            },
        );
    }

    pub fn consume(&self, client_id: &str) -> Option<PendingAdoption> {
        self.consume_at(client_id, Instant::now())
    }

    pub fn consume_at(&self, client_id: &str, now: Instant) -> Option<PendingAdoption> {
        let mut table = self.lock();
        evict_pending_locked(&mut table, now);
        table.remove(client_id).map(|record| record.tags)
    }

    #[cfg(test)]
    pub fn contains(&self, client_id: &str) -> bool {
        self.contains_at(client_id, Instant::now())
    }

    #[cfg(test)]
    pub fn contains_at(&self, client_id: &str, now: Instant) -> bool {
        let mut table = self.lock();
        evict_pending_locked(&mut table, now);
        table.contains_key(client_id)
    }

    #[cfg(test)]
    pub fn peek_tags(&self, client_id: &str) -> Option<PendingAdoption> {
        let mut table = self.lock();
        evict_pending_locked(&mut table, Instant::now());
        table.get(client_id).map(|record| record.tags.clone())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, PendingAdoptionRecord>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn evict_pending_locked(table: &mut HashMap<String, PendingAdoptionRecord>, now: Instant) {
    table.retain(|_, record| now.saturating_duration_since(record.recorded) < PENDING_ADOPTION_TTL);
}

/// Per-admin and per-client adoption attempt limiter.
#[derive(Debug, Default)]
pub struct AdoptRateLimiter {
    inner: Mutex<HashMap<String, (Instant, u32)>>,
}

impl AdoptRateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `Err(retry_after_secs)` when either the admin or the client is over the limit.
    pub fn check(&self, username: &str, client_id: &str) -> Result<(), u64> {
        self.check_at(username, client_id, Instant::now())
    }

    pub fn check_at(&self, username: &str, client_id: &str, now: Instant) -> Result<(), u64> {
        let mut table = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let user_key = format!("user:{username}");
        let client_key = format!("client:{client_id}");
        bump_bucket(&mut table, &user_key, now)?;
        bump_bucket(&mut table, &client_key, now)
    }
}

fn bump_bucket(
    table: &mut HashMap<String, (Instant, u32)>,
    key: &str,
    now: Instant,
) -> Result<(), u64> {
    let entry = table.entry(key.to_string()).or_insert((now, 0));
    if now.saturating_duration_since(entry.0) >= ADOPT_RATE_WINDOW {
        *entry = (now, 0);
    }
    if entry.1 >= ADOPT_RATE_LIMIT {
        let elapsed = now.saturating_duration_since(entry.0);
        let retry = ADOPT_RATE_WINDOW.saturating_sub(elapsed).as_secs().max(1);
        return Err(retry);
    }
    entry.1 += 1;
    Ok(())
}

/// Shared adoption runtime stored on [`crate::api::RuntimeState`].
#[derive(Debug)]
pub struct AdoptionRuntime {
    config: Mutex<AdoptionServerConfig>,
    pub pending: PendingAdoptions,
    pub limiter: AdoptRateLimiter,
}

impl Default for AdoptionRuntime {
    fn default() -> Self {
        Self {
            config: Mutex::new(AdoptionServerConfig::from_env()),
            pending: PendingAdoptions::new(),
            limiter: AdoptRateLimiter::new(),
        }
    }
}

impl AdoptionRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn configure(&self, config: AdoptionServerConfig) {
        *self
            .config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = config;
    }

    pub fn config(&self) -> AdoptionServerConfig {
        self.config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn ca_sha256(&self) -> Option<String> {
        self.config()
            .ca_pem
            .as_deref()
            .filter(|pem| pem.contains("BEGIN CERTIFICATE"))
            .map(ca_sha256_hex)
    }
}

impl AdoptionServerConfig {
    pub fn from_env() -> Self {
        let tls_enabled = std::env::var("SIGNAGE_TLS").as_deref() != Ok("0");
        let web_port = listen_port_from_env();
        let hostname = local_hostname();
        let cert_path = tls_cert_path_from_env();
        let cert_pem = cert_path
            .as_deref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .filter(|pem| pem.contains("BEGIN CERTIFICATE"));
        let ca_pem = crate::discovery::load_published_ca(cert_path.as_deref());
        let public_url = std::env::var("SIGNAGE_PUBLIC_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        Self {
            tls_enabled,
            web_port,
            hostname,
            cert_pem,
            ca_pem,
            public_url,
        }
    }
}

pub fn valid_pairing_code(code: &str) -> bool {
    code.len() == 6 && code.bytes().all(|byte| byte.is_ascii_digit())
}

pub fn ca_sha256_hex(ca_pem: &str) -> String {
    hex_encode(&Sha256::digest(ca_pem.as_bytes()))
}

pub fn password_scalar(code: &str) -> Result<Scalar, AdoptionError> {
    if !valid_pairing_code(code) {
        return Err(AdoptionError::InvalidCode);
    }
    let mut hasher = Sha512::new();
    hasher.update(W_HASH_PREFIX);
    hasher.update(code.as_bytes());
    let digest = hasher.finalize();
    let mut wide = [0u8; 64];
    wide.copy_from_slice(&digest);
    let scalar = Scalar::from_bytes_mod_order_wide(&wide);
    if scalar == Scalar::ZERO {
        return Err(AdoptionError::InvalidCode);
    }
    Ok(scalar)
}

fn w_bytes_be(w: &Scalar) -> [u8; 32] {
    let le = w.to_bytes();
    let mut be = [0u8; 32];
    for (index, byte) in le.iter().enumerate() {
        be[31 - index] = *byte;
    }
    be
}

fn random_scalar() -> Scalar {
    loop {
        let mut wide = [0u8; 64];
        OsRng.fill_bytes(&mut wide);
        let scalar = Scalar::from_bytes_mod_order_wide(&wide);
        if scalar != Scalar::ZERO {
            return scalar;
        }
    }
}

fn decode_point(bytes: &[u8]) -> Result<EdwardsPoint, AdoptionError> {
    if bytes.len() != SHARE_BYTES {
        return Err(AdoptionError::BadShare);
    }
    let mut encoding = [0u8; 32];
    encoding.copy_from_slice(bytes);
    let compressed = CompressedEdwardsY(encoding);
    let point = compressed.decompress().ok_or(AdoptionError::BadShare)?;
    if point.is_identity() || !point.is_torsion_free() {
        return Err(AdoptionError::BadShare);
    }
    Ok(point)
}

fn spake_mask(hex: &str) -> EdwardsPoint {
    let raw = hex_decode(hex).expect("SPAKE2 mask hex");
    decode_point(&raw).expect("SPAKE2 mask point")
}

fn len_prefix(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + data.len());
    out.extend_from_slice(&(data.len() as u64).to_le_bytes());
    out.extend_from_slice(data);
    out
}

fn adoption_aad(
    nonce_a: &[u8],
    nonce_b: &[u8],
    client_id: &str,
    pubkey_fingerprint: &str,
) -> Vec<u8> {
    let mut aad = Vec::new();
    aad.extend_from_slice(ADOPTION_PROTOCOL.as_bytes());
    aad.push(0);
    aad.extend_from_slice(nonce_a);
    aad.extend_from_slice(nonce_b);
    aad.extend_from_slice(client_id.as_bytes());
    aad.push(0);
    aad.extend_from_slice(pubkey_fingerprint.as_bytes());
    aad
}

fn hkdf_sha256(ikm: &[u8], info: &[u8], length: usize) -> Vec<u8> {
    let hk = Hkdf::<Sha256>::new(None, ikm);
    let mut okm = vec![0u8; length];
    hk.expand(info, &mut okm).expect("HKDF length");
    okm
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC key");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

struct Spake2Adopter {
    w: Scalar,
    scalar: Scalar,
    share: [u8; 32],
    transcript: Option<Vec<u8>>,
    ka: Option<[u8; 16]>,
    kc_a: Option<[u8; 16]>,
    kc_b: Option<[u8; 16]>,
}

impl Spake2Adopter {
    fn new(code: &str) -> Result<Self, AdoptionError> {
        let w = password_scalar(code)?;
        let scalar = random_scalar();
        let mask = spake_mask(M_HEX);
        let share_point = ED25519_BASEPOINT_POINT * scalar + mask * w;
        Ok(Self {
            w,
            scalar,
            share: share_point.compress().to_bytes(),
            transcript: None,
            ka: None,
            kc_a: None,
            kc_b: None,
        })
    }

    fn finish(
        &mut self,
        peer_share: &[u8],
        identity_b: &[u8],
        aad: &[u8],
    ) -> Result<(), AdoptionError> {
        let peer = decode_point(peer_share)?;
        let mask_n = spake_mask(N_HEX);
        let unmasked = peer - mask_n * self.w;
        let shared = unmasked.mul_by_cofactor() * self.scalar;
        if shared.is_identity() {
            return Err(AdoptionError::Protocol(
                "SPAKE2 shared point is the identity".to_string(),
            ));
        }
        let encoded_k = shared.compress().to_bytes();
        let w_be = w_bytes_be(&self.w);
        let mut transcript = Vec::new();
        transcript.extend(len_prefix(SPAKE_A_IDENTITY));
        transcript.extend(len_prefix(identity_b));
        transcript.extend(len_prefix(&self.share));
        transcript.extend(len_prefix(peer_share));
        transcript.extend(len_prefix(&encoded_k));
        transcript.extend(len_prefix(&w_be));
        let digest = Sha256::digest(&transcript);
        let mut ka = [0u8; 16];
        ka.copy_from_slice(&digest[16..]);
        let mut confirm_info = b"ConfirmationKeys".to_vec();
        confirm_info.extend_from_slice(aad);
        let confirm = hkdf_sha256(&ka, &confirm_info, 32);
        let mut kc_a = [0u8; 16];
        let mut kc_b = [0u8; 16];
        kc_a.copy_from_slice(&confirm[..16]);
        kc_b.copy_from_slice(&confirm[16..]);
        self.transcript = Some(transcript);
        self.ka = Some(ka);
        self.kc_a = Some(kc_a);
        self.kc_b = Some(kc_b);
        Ok(())
    }

    fn confirmation_mac(&self) -> Result<[u8; 32], AdoptionError> {
        let transcript = self
            .transcript
            .as_ref()
            .ok_or_else(|| AdoptionError::Protocol("SPAKE2 is not finished".to_string()))?;
        let key = self
            .kc_a
            .ok_or_else(|| AdoptionError::Protocol("SPAKE2 is not finished".to_string()))?;
        Ok(hmac_sha256(&key, transcript))
    }

    fn verify_peer_confirmation(&self, mac: &[u8]) -> bool {
        let Some(transcript) = self.transcript.as_ref() else {
            return false;
        };
        let Some(key) = self.kc_b else {
            return false;
        };
        if mac.len() != MAC_BYTES {
            return false;
        }
        let expected = hmac_sha256(&key, transcript);
        expected.ct_eq(mac).unwrap_u8() == 1
    }

    fn session_keys(&self) -> Result<([u8; 32], [u8; 32]), AdoptionError> {
        let transcript = self
            .transcript
            .as_ref()
            .ok_or_else(|| AdoptionError::Protocol("SPAKE2 is not finished".to_string()))?;
        let digest = Sha256::digest(transcript);
        let okm = hkdf_sha256(&digest, AEAD_INFO, 64);
        let mut key_ab = [0u8; 32];
        let mut key_ba = [0u8; 32];
        key_ab.copy_from_slice(&okm[..32]);
        key_ba.copy_from_slice(&okm[32..]);
        Ok((key_ab, key_ba))
    }
}

struct AeadChannel {
    send_key: [u8; 32],
    recv_key: [u8; 32],
    send_counter: u64,
    recv_counter: u64,
}

impl AeadChannel {
    fn new(send_key: [u8; 32], recv_key: [u8; 32]) -> Self {
        Self {
            send_key,
            recv_key,
            send_counter: 0,
            recv_counter: 0,
        }
    }

    fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, AdoptionError> {
        let nonce = aead_nonce(DIR_ADOPTER_TO_PLAYER, self.send_counter);
        self.send_counter = self.send_counter.saturating_add(1);
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.send_key));
        cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: plaintext,
                    aad: AEAD_FRAME_AAD,
                },
            )
            .map_err(|_| AdoptionError::Protocol("AEAD encrypt failed".to_string()))
    }

    fn decrypt(&mut self, payload: &[u8]) -> Result<Vec<u8>, AdoptionError> {
        let nonce = aead_nonce(DIR_PLAYER_TO_ADOPTER, self.recv_counter);
        self.recv_counter = self.recv_counter.saturating_add(1);
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.recv_key));
        cipher
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: payload,
                    aad: AEAD_FRAME_AAD,
                },
            )
            .map_err(|_| AdoptionError::Protocol("AEAD authentication failed".to_string()))
    }
}

fn aead_nonce(direction: u32, counter: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[..4].copy_from_slice(&direction.to_be_bytes());
    nonce[4..].copy_from_slice(&counter.to_be_bytes());
    nonce
}

async fn send_frame(
    stream: &mut TcpStream,
    payload: &[u8],
    limit: Duration,
) -> Result<(), AdoptionError> {
    if payload.is_empty() || payload.len() > FRAME_MAX_BYTES {
        return Err(AdoptionError::Protocol("frame size is invalid".to_string()));
    }
    let mut header = (payload.len() as u32).to_be_bytes().to_vec();
    header.extend_from_slice(payload);
    timeout(limit, stream.write_all(&header))
        .await
        .map_err(|_| AdoptionError::Unreachable("write timed out".to_string()))?
        .map_err(|error| AdoptionError::Unreachable(error.to_string()))
}

async fn recv_exact(
    stream: &mut TcpStream,
    size: usize,
    limit: Duration,
) -> Result<Vec<u8>, AdoptionError> {
    let mut buffer = vec![0u8; size];
    timeout(limit, stream.read_exact(&mut buffer))
        .await
        .map_err(|_| AdoptionError::Unreachable("read timed out".to_string()))?
        .map_err(|error| AdoptionError::Unreachable(error.to_string()))?;
    Ok(buffer)
}

async fn recv_frame(stream: &mut TcpStream, limit: Duration) -> Result<Vec<u8>, AdoptionError> {
    let header = recv_exact(stream, 4, limit).await?;
    let size = u32::from_be_bytes(header.try_into().unwrap()) as usize;
    if !(1..=FRAME_MAX_BYTES).contains(&size) {
        return Err(AdoptionError::Protocol("frame size is invalid".to_string()));
    }
    recv_exact(stream, size, limit).await
}

async fn send_json(
    stream: &mut TcpStream,
    payload: &Value,
    limit: Duration,
) -> Result<(), AdoptionError> {
    let bytes =
        serde_json::to_vec(payload).map_err(|error| AdoptionError::Protocol(error.to_string()))?;
    send_frame(stream, &bytes, limit).await
}

async fn recv_json(stream: &mut TcpStream, limit: Duration) -> Result<Value, AdoptionError> {
    let frame = recv_frame(stream, limit).await?;
    parse_json_object(&frame)
}

fn parse_json_object(raw: &[u8]) -> Result<Value, AdoptionError> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| AdoptionError::Protocol("JSON is not UTF-8".to_string()))?;
    let mut deserializer = serde_json::Deserializer::from_str(text);
    let value = UniqueJson::deserialize(&mut deserializer)
        .map_err(|error| AdoptionError::Protocol(error.to_string()))?
        .0;
    deserializer
        .end()
        .map_err(|error| AdoptionError::Protocol(error.to_string()))?;
    if !value.is_object() {
        return Err(AdoptionError::Protocol(
            "JSON payload must be an object".to_string(),
        ));
    }
    Ok(value)
}

struct UniqueJson(Value);

impl<'de> serde::Deserialize<'de> for UniqueJson {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(UniqueJsonVisitor)
    }
}

struct UniqueJsonVisitor;

impl<'de> serde::de::Visitor<'de> for UniqueJsonVisitor {
    type Value = UniqueJson;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("a JSON value without duplicate object keys")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(UniqueJson(Value::Bool(value)))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(UniqueJson(Value::Number(value.into())))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok(UniqueJson(Value::Number(value.into())))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .map(UniqueJson)
            .ok_or_else(|| E::custom("non-standard JSON number"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok(UniqueJson(Value::String(value.to_string())))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(UniqueJson(Value::String(value)))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(UniqueJson(Value::Null))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(UniqueJson(Value::Null))
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: serde::de::SeqAccess<'de>,
    {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element::<UniqueJson>()? {
            items.push(item.0);
        }
        Ok(UniqueJson(Value::Array(items)))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: serde::de::MapAccess<'de>,
    {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(serde::de::Error::custom("JSON contains duplicate fields"));
            }
            let value = map.next_value::<UniqueJson>()?;
            object.insert(key, value.0);
        }
        Ok(UniqueJson(Value::Object(object)))
    }
}

fn json_str<'a>(value: &'a Value, key: &str) -> Result<&'a str, AdoptionError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| AdoptionError::Protocol(format!("missing {key}")))
}

fn hex_bytes(value: &str, size: usize, name: &str) -> Result<Vec<u8>, AdoptionError> {
    if value.len() != size * 2
        || !value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(AdoptionError::Protocol(format!("{name} is invalid")));
    }
    hex_decode(value).ok_or_else(|| AdoptionError::Protocol(format!("{name} is invalid")))
}

fn map_player_error(code: &str) -> AdoptionError {
    match code {
        "busy" => AdoptionError::Busy,
        "paused" => AdoptionError::Paused,
        "already_adopted" => AdoptionError::AlreadyAdopted,
        "confirm_failed" => AdoptionError::ConfirmFailed,
        "bad_share" => AdoptionError::BadShare,
        other => AdoptionError::Protocol(other.to_string()),
    }
}

fn random_nonce() -> [u8; NONCE_BYTES] {
    let mut nonce = [0u8; NONCE_BYTES];
    OsRng.fill_bytes(&mut nonce);
    nonce
}

/// Run the adopter handshake against one discovered player.
pub async fn adopt_player(
    target: &AdoptionTarget,
    pairing_code: &str,
    payload: &AdoptionPayload,
) -> Result<AdoptionSuccess, AdoptionError> {
    if !valid_pairing_code(pairing_code) {
        return Err(AdoptionError::InvalidCode);
    }
    if payload.ca_pem.len() > MAX_CA_PEM_BYTES
        || !payload.ca_pem.contains("BEGIN CERTIFICATE")
        || payload.ca_sha256 != ca_sha256_hex(&payload.ca_pem)
    {
        return Err(AdoptionError::MissingCa);
    }
    let addr = SocketAddr::new(target.ip, target.adoption_port);
    let mut stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| AdoptionError::Unreachable("connect timed out".to_string()))?
        .map_err(|error| AdoptionError::Unreachable(error.to_string()))?;
    stream
        .set_nodelay(true)
        .map_err(|error| AdoptionError::Unreachable(error.to_string()))?;

    let mut party = Spake2Adopter::new(pairing_code)?;
    let nonce_a = random_nonce();
    send_json(
        &mut stream,
        &serde_json::json!({
            "type": "hello",
            "protocol": ADOPTION_PROTOCOL,
            "nonce": hex_encode(&nonce_a),
            "spake_share": hex_encode(&party.share),
        }),
        HANDSHAKE_TIMEOUT,
    )
    .await?;

    let hello = recv_json(&mut stream, HANDSHAKE_TIMEOUT).await?;
    if hello.get("type").and_then(Value::as_str) == Some("error") {
        let code = hello
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("protocol_error");
        return Err(map_player_error(code));
    }
    if hello.get("type").and_then(Value::as_str) != Some("hello")
        || hello.get("protocol").and_then(Value::as_str) != Some(ADOPTION_PROTOCOL)
    {
        return Err(AdoptionError::Protocol(
            "unexpected hello reply".to_string(),
        ));
    }
    let nonce_b = hex_bytes(json_str(&hello, "nonce")?, NONCE_BYTES, "nonce")?;
    let client_id = json_str(&hello, "client_id")?.to_string();
    if client_id != target.client_id {
        return Err(AdoptionError::ClientIdMismatch);
    }
    let pubkey = hex_bytes(json_str(&hello, "pubkey")?, 32, "pubkey")?;
    let fingerprint = json_str(&hello, "pubkey_fingerprint")?.to_string();
    let computed = hex_encode(&Sha256::digest(&pubkey));
    if computed != fingerprint || fingerprint != target.pubkey_fingerprint {
        return Err(AdoptionError::FingerprintMismatch);
    }
    let share_b = hex_bytes(json_str(&hello, "spake_share")?, SHARE_BYTES, "spake_share")?;
    let aad = adoption_aad(&nonce_a, &nonce_b, &client_id, &fingerprint);
    party.finish(&share_b, client_id.as_bytes(), &aad)?;
    let mac_a = party.confirmation_mac()?;
    send_json(
        &mut stream,
        &serde_json::json!({
            "type": "confirm",
            "protocol": ADOPTION_PROTOCOL,
            "mac": hex_encode(&mac_a),
        }),
        HANDSHAKE_TIMEOUT,
    )
    .await?;
    let confirm = recv_json(&mut stream, HANDSHAKE_TIMEOUT).await?;
    if confirm.get("type").and_then(Value::as_str) == Some("error") {
        let code = confirm
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("protocol_error");
        return Err(map_player_error(code));
    }
    if confirm.get("type").and_then(Value::as_str) != Some("confirm")
        || confirm.get("protocol").and_then(Value::as_str) != Some(ADOPTION_PROTOCOL)
    {
        return Err(AdoptionError::Protocol(
            "unexpected confirm reply".to_string(),
        ));
    }
    let mac_b = hex_bytes(json_str(&confirm, "mac")?, MAC_BYTES, "mac")?;
    if !party.verify_peer_confirmation(&mac_b) {
        return Err(AdoptionError::ConfirmFailed);
    }
    let (key_ab, key_ba) = party.session_keys()?;
    let mut channel = AeadChannel::new(key_ab, key_ba);
    let servers = if payload.servers.is_empty() {
        vec![payload.server_url.clone()]
    } else {
        payload.servers.clone()
    };
    let mut body = serde_json::json!({
        "server_url": payload.server_url,
        "ca_pem": payload.ca_pem,
        "ca_sha256": payload.ca_sha256,
        "servers": servers,
    });
    if let Some(site) = payload.site.as_deref().filter(|value| !value.is_empty()) {
        body["site"] = Value::String(site.to_string());
    }
    if let Some(building) = payload
        .building
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        body["building"] = Value::String(building.to_string());
    }
    let plaintext =
        serde_json::to_vec(&body).map_err(|error| AdoptionError::Protocol(error.to_string()))?;
    let ciphertext = channel.encrypt(&plaintext)?;
    send_frame(&mut stream, &ciphertext, PAYLOAD_TIMEOUT).await?;
    let reply_frame = recv_frame(&mut stream, PAYLOAD_TIMEOUT).await?;
    let reply_plain = channel.decrypt(&reply_frame)?;
    let reply = parse_json_object(&reply_plain)?;
    if reply.get("ok") == Some(&Value::Bool(true)) {
        let reply_id = reply
            .get("client_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if reply_id != target.client_id {
            return Err(AdoptionError::ClientIdMismatch);
        }
        if reply.get("client_auth_token").is_some() || reply.get("token").is_some() {
            return Err(AdoptionError::Protocol(
                "player returned a forbidden token field".to_string(),
            ));
        }
        return Ok(AdoptionSuccess {
            client_id: reply_id.to_string(),
        });
    }
    let error = reply
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("invalid_payload");
    Err(AdoptionError::InvalidPayload(error.to_string()))
}

pub fn parse_certificate_sans(cert_pem: &str) -> Result<CertificateSans, AdoptionError> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(cert_pem.as_bytes())
        .map_err(|error| AdoptionError::Protocol(error.to_string()))?;
    let (_, cert) = X509Certificate::from_der(&pem.contents)
        .map_err(|error| AdoptionError::Protocol(error.to_string()))?;
    let mut sans = CertificateSans::default();
    if let Ok(Some(extension)) = cert.subject_alternative_name() {
        for name in &extension.value.general_names {
            match name {
                GeneralName::DNSName(dns) => sans.dns_names.push(dns.to_ascii_lowercase()),
                GeneralName::IPAddress(raw) => {
                    if let Some(ip) = parse_san_ip(raw) {
                        sans.ip_addrs.push(ip);
                    }
                }
                _ => {}
            }
        }
    }
    Ok(sans)
}

fn parse_san_ip(raw: &[u8]) -> Option<IpAddr> {
    match raw.len() {
        4 => Some(IpAddr::V4(Ipv4Addr::new(raw[0], raw[1], raw[2], raw[3]))),
        16 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(raw);
            Some(IpAddr::V6(Ipv6Addr::from(octets)))
        }
        _ => None,
    }
}

fn origin_url(scheme: &str, host: &str, port: u16) -> String {
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    format!("{scheme}://{host}:{port}")
}

fn host_in_sans(host: &str, sans: &CertificateSans) -> bool {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return sans.ip_addrs.contains(&ip);
    }
    let lowered = host
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    sans.dns_names.iter().any(|name| name == &lowered)
}

fn local_ips() -> Vec<IpAddr> {
    let mut ips = Vec::new();
    if let Ok(ifaces) = std::fs::read_to_string("/proc/net/fib_trie") {
        let _ = ifaces;
    }
    // UDP connect trick against a public resolver is avoided; enumerate via hostname lookup.
    if let Ok(hostname) = std::env::var("HOSTNAME") {
        let _ = hostname;
    }
    if let Ok(addrs) = std::net::ToSocketAddrs::to_socket_addrs(&(local_hostname().as_str(), 0)) {
        for addr in addrs {
            if !ips.contains(&addr.ip()) {
                ips.push(addr.ip());
            }
        }
    }
    if !ips.contains(&IpAddr::V4(Ipv4Addr::LOCALHOST)) {
        ips.push(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    ips
}

fn outbound_ip_toward(peer: IpAddr) -> Option<IpAddr> {
    let bind = if peer.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    };
    let socket = std::net::UdpSocket::bind(bind).ok()?;
    socket.connect(SocketAddr::new(peer, 9)).ok()?;
    socket.local_addr().ok().map(|addr| addr.ip())
}

/// Choose the adoption `server_url` from TLS SANs, preferring the local hostname.
pub fn select_adoption_server_url(
    config: &AdoptionServerConfig,
    player_ip: IpAddr,
) -> Result<String, AdoptionError> {
    let scheme = if config.tls_enabled { "https" } else { "http" };
    if !config.tls_enabled {
        let loopback = if player_ip.is_loopback() {
            player_ip
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };
        if loopback.is_loopback() && player_ip.is_loopback() {
            return Ok(origin_url("http", "127.0.0.1", config.web_port));
        }
        return Err(AdoptionError::NoServerUrl);
    }
    let cert_pem = config
        .cert_pem
        .as_deref()
        .ok_or(AdoptionError::NoServerUrl)?;
    let sans = parse_certificate_sans(cert_pem)?;

    if let Some(public) = config.public_url.as_deref() {
        if let Some(host) = url_host(public) {
            if host_in_sans(&host, &sans) {
                return Ok(normalize_https_origin(public, config.web_port));
            }
        }
    }

    let hostname = config.hostname.trim();
    if !hostname.is_empty() && host_in_sans(hostname, &sans) {
        return Ok(origin_url(scheme, hostname, config.web_port));
    }
    if host_in_sans("signage-server", &sans) {
        return Ok(origin_url(scheme, "signage-server", config.web_port));
    }

    if let Some(outbound) = outbound_ip_toward(player_ip) {
        if host_in_sans(&outbound.to_string(), &sans) {
            return Ok(origin_url(scheme, &outbound.to_string(), config.web_port));
        }
    }
    for ip in local_ips() {
        if host_in_sans(&ip.to_string(), &sans) {
            return Ok(origin_url(scheme, &ip.to_string(), config.web_port));
        }
    }
    if host_in_sans("localhost", &sans) && player_ip.is_loopback() {
        return Ok(origin_url(scheme, "localhost", config.web_port));
    }
    Err(AdoptionError::NoServerUrl)
}

fn url_host(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    parsed.host_str().map(|host| host.to_string())
}

fn normalize_https_origin(url: &str, fallback_port: u16) -> String {
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(host) = parsed.host_str() {
            let port = parsed.port().unwrap_or(fallback_port);
            return origin_url("https", host, port);
        }
    }
    url.trim_end_matches('/').to_string()
}

pub fn build_adoption_payload(
    config: &AdoptionServerConfig,
    player_ip: IpAddr,
) -> Result<AdoptionPayload, AdoptionError> {
    let ca_pem = config
        .ca_pem
        .as_deref()
        .filter(|pem| pem.contains("BEGIN CERTIFICATE"))
        .ok_or(AdoptionError::MissingCa)?
        .to_string();
    if ca_pem.len() > MAX_CA_PEM_BYTES {
        return Err(AdoptionError::MissingCa);
    }
    let server_url = select_adoption_server_url(config, player_ip)?;
    Ok(AdoptionPayload {
        ca_sha256: ca_sha256_hex(&ca_pem),
        ca_pem,
        servers: vec![server_url.clone()],
        server_url,
        site: None,
        building: None,
    })
}

/// Normalize a player-facing origin the same way check-in `servers[]` does.
pub fn normalize_adoption_server_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return None;
    }
    if parsed.path() != "/" && !parsed.path().is_empty() {
        return None;
    }
    let host = parsed.host_str()?;
    if host.is_empty() {
        return None;
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        return None;
    }
    let scheme = parsed.scheme();
    let loopback = matches!(host, "127.0.0.1" | "localhost" | "::1");
    if scheme == "http" {
        if !loopback {
            return None;
        }
    } else if scheme != "https" {
        return None;
    }
    let host_for_origin = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let mut origin = format!("{scheme}://{host_for_origin}");
    if let Some(port) = parsed.port() {
        origin.push(':');
        origin.push_str(&port.to_string());
    }
    Some(origin)
}

/// Ordered adoption `servers[]`: SAN-aware primary first, then extra URLs.
/// Cluster hooks may replace the list for `(client_id, site, building)`.
pub fn derive_adoption_servers(
    primary: &str,
    extra: &[String],
    hook_servers: Option<Vec<String>>,
) -> Vec<String> {
    if let Some(supplied) = hook_servers {
        let mut normalized = Vec::new();
        for item in &supplied {
            if normalized.len() >= MAX_ADOPTION_SERVERS {
                break;
            }
            let Some(origin) = normalize_adoption_server_url(item) else {
                continue;
            };
            if !normalized.iter().any(|existing| existing == &origin) {
                normalized.push(origin);
            }
        }
        if !normalized.is_empty() {
            if let Some(primary_origin) = normalize_adoption_server_url(primary) {
                if !normalized.iter().any(|existing| existing == &primary_origin) {
                    normalized.insert(0, primary_origin);
                    normalized.truncate(MAX_ADOPTION_SERVERS);
                }
            }
            return normalized;
        }
    }
    normalize_adoption_servers_list(primary, extra)
}

fn normalize_adoption_servers_list(primary: &str, extra: &[String]) -> Vec<String> {
    let mut servers = Vec::new();
    let primary_origin = normalize_adoption_server_url(primary)
        .unwrap_or_else(|| primary.trim().trim_end_matches('/').to_string());
    if !primary_origin.is_empty() {
        servers.push(primary_origin.clone());
    }
    for item in extra {
        if servers.len() >= MAX_ADOPTION_SERVERS {
            break;
        }
        let Some(origin) = normalize_adoption_server_url(item) else {
            continue;
        };
        if !servers.iter().any(|existing| existing == &origin) {
            servers.push(origin);
        }
    }
    if servers.is_empty() && !primary_origin.is_empty() {
        servers.push(primary_origin);
    }
    servers
}

fn listen_port_from_env() -> u16 {
    std::env::var("SIGNAGE_LISTEN_ADDR")
        .ok()
        .and_then(|value| value.parse::<SocketAddr>().ok())
        .map(|addr| addr.port())
        .unwrap_or(3000)
}

fn local_hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "localhost".to_string())
}

fn tls_cert_path_from_env() -> Option<String> {
    if let Ok(path) = std::env::var("SIGNAGE_TLS_CERT") {
        if !path.trim().is_empty() {
            return Some(path);
        }
    }
    let mut anchors = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            anchors.push(dir.join("certs/signage-server.crt"));
            if let Some(parent) = dir.parent() {
                anchors.push(parent.join("certs/signage-server.crt"));
            }
        }
    }
    anchors.push(std::path::PathBuf::from("certs/signage-server.crt"));
    anchors
        .into_iter()
        .find_map(|path| path.is_file().then(|| path.to_string_lossy().into_owned()))
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hex_decode(value: &str) -> Option<Vec<u8>> {
    if value.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(value.len() / 2);
    let bytes = value.as_bytes();
    for chunk in bytes.chunks(2) {
        let text = std::str::from_utf8(chunk).ok()?;
        out.push(u8::from_str_radix(text, 16).ok()?);
    }
    Some(out)
}

/// Shared handle type used by RuntimeState.
pub type SharedAdoptionRuntime = Arc<AdoptionRuntime>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    fn python_password_scalar(code: &str) -> String {
        let script = r#"
import hashlib, sys
code = sys.argv[1]
L = 2**252 + 27742317777372353535851937790883648493
digest = hashlib.sha512(b'screentra-cast-adoption-w-v1\0' + code.encode('ascii')).digest()
w = int.from_bytes(digest, 'little') % L
print(w.to_bytes(32, 'big').hex())
"#;
        let output = Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(code)
            .output()
            .expect("python3");
        assert!(output.status.success(), "{:?}", output);
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn password_scalar_matches_python_listener() {
        for code in ["000000", "123456", "999999"] {
            let scalar = password_scalar(code).unwrap();
            assert_eq!(
                hex_encode(&w_bytes_be(&scalar)),
                python_password_scalar(code)
            );
        }
        assert!(password_scalar("12345").is_err());
        assert!(password_scalar("1234567").is_err());
        assert!(password_scalar("12 456").is_err());
    }

    #[test]
    fn pairing_code_must_be_six_digits() {
        assert!(valid_pairing_code("000000"));
        assert!(valid_pairing_code("123456"));
        assert!(!valid_pairing_code("12345"));
        assert!(!valid_pairing_code("1234567"));
        assert!(!valid_pairing_code("abcdef"));
    }

    #[test]
    fn pending_adoptions_expire_after_ttl() {
        let pending = PendingAdoptions::new();
        let t0 = Instant::now();
        pending.record_at("ripley-1", t0);
        assert!(pending.contains_at("ripley-1", t0 + Duration::from_secs(60)));
        assert!(!pending.contains_at(
            "ripley-1",
            t0 + PENDING_ADOPTION_TTL + Duration::from_secs(1)
        ));
        pending.record_at("ripley-2", t0);
        assert!(pending.consume_at("ripley-2", t0).is_some());
        assert!(pending.consume_at("ripley-2", t0).is_none());
        pending.record_at_with_tags(
            "ripley-3",
            t0,
            PendingAdoption {
                site: Some("HQ".into()),
                building: Some("West".into()),
            },
        );
        let tags = pending.consume_at("ripley-3", t0).expect("pending tags");
        assert_eq!(tags.site.as_deref(), Some("HQ"));
        assert_eq!(tags.building.as_deref(), Some("West"));
    }

    #[test]
    fn adoption_servers_keep_primary_first_and_accept_hook_override() {
        let derived = derive_adoption_servers(
            "https://signage.example:3000",
            &[
                "https://standby.example:3000".into(),
                "http://evil.example".into(),
            ],
            None,
        );
        assert_eq!(
            derived,
            vec![
                "https://signage.example:3000".to_string(),
                "https://standby.example:3000".to_string()
            ]
        );
        let hooked = derive_adoption_servers(
            "https://signage.example:3000",
            &[],
            Some(vec![
                "https://site-primary.example".into(),
                "https://site-standby.example".into(),
            ]),
        );
        assert_eq!(
            hooked,
            vec![
                "https://signage.example:3000".to_string(),
                "https://site-primary.example".to_string(),
                "https://site-standby.example".to_string()
            ]
        );
        let hooked_keeps_order = derive_adoption_servers(
            "https://signage.example:3000",
            &[],
            Some(vec![
                "https://site-primary.example".into(),
                "https://signage.example:3000".into(),
            ]),
        );
        assert_eq!(
            hooked_keeps_order,
            vec![
                "https://site-primary.example".to_string(),
                "https://signage.example:3000".to_string()
            ]
        );
        let fallback = derive_adoption_servers("https://localhost:3000", &[], Some(vec![]));
        assert_eq!(fallback, vec!["https://localhost:3000".to_string()]);
    }

    #[test]
    fn adopt_rate_limiter_caps_user_and_client() {
        let limiter = AdoptRateLimiter::new();
        let t0 = Instant::now();
        for _ in 0..ADOPT_RATE_LIMIT {
            limiter.check_at("admin", "client-a", t0).unwrap();
        }
        assert!(limiter.check_at("admin", "client-b", t0).is_err());
        let limiter = AdoptRateLimiter::new();
        for index in 0..ADOPT_RATE_LIMIT {
            limiter
                .check_at(&format!("admin-{index}"), "shared-client", t0)
                .unwrap();
        }
        assert!(limiter.check_at("admin-x", "shared-client", t0).is_err());
        limiter
            .check_at(
                "admin-x",
                "shared-client",
                t0 + ADOPT_RATE_WINDOW + Duration::from_secs(1),
            )
            .unwrap();
    }

    fn generate_cert_with_sans(sans: &str) -> (String, String) {
        let dir =
            std::env::temp_dir().join(format!("screentra-adopt-cert-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = dir.join("ca.key");
        let cert = dir.join("ca.crt");
        let status = Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-keyout",
                key.to_str().unwrap(),
                "-out",
                cert.to_str().unwrap(),
                "-days",
                "1",
                "-nodes",
                "-subj",
                "/CN=Screentra Test",
                "-addext",
                &format!("subjectAltName={sans}"),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        let pem = std::fs::read_to_string(&cert).unwrap();
        let key_pem = std::fs::read_to_string(&key).unwrap();
        let _ = std::fs::remove_dir_all(dir);
        (pem, key_pem)
    }

    #[test]
    fn san_aware_url_prefers_hostname_then_san_ip() {
        let hostname = local_hostname();
        let (cert, _) = generate_cert_with_sans(&format!(
            "DNS:{hostname},DNS:signage-server,DNS:localhost,IP:127.0.0.1,IP:10.9.8.7"
        ));
        let config = AdoptionServerConfig {
            tls_enabled: true,
            web_port: 3000,
            hostname: hostname.clone(),
            cert_pem: Some(cert.clone()),
            ca_pem: Some(cert.clone()),
            public_url: None,
        };
        let url =
            select_adoption_server_url(&config, IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))).unwrap();
        assert_eq!(url, format!("https://{hostname}:3000"));

        let (cert_ip_only, _) = generate_cert_with_sans("IP:127.0.0.1");
        let config_ip = AdoptionServerConfig {
            tls_enabled: true,
            web_port: 3443,
            hostname: "not-in-cert".into(),
            cert_pem: Some(cert_ip_only),
            ca_pem: Some(cert),
            public_url: None,
        };
        let url = select_adoption_server_url(&config_ip, IpAddr::V4(Ipv4Addr::LOCALHOST)).unwrap();
        assert_eq!(url, "https://127.0.0.1:3443");

        let (cert_other, _) = generate_cert_with_sans("DNS:other.example");
        let config_miss = AdoptionServerConfig {
            tls_enabled: true,
            web_port: 3000,
            hostname: "not-in-cert".into(),
            cert_pem: Some(cert_other),
            ca_pem: None,
            public_url: None,
        };
        assert!(
            select_adoption_server_url(&config_miss, IpAddr::V4(Ipv4Addr::new(10, 0, 0, 8)))
                .is_err()
        );
    }

    #[test]
    fn http_adoption_url_is_loopback_only() {
        let config = AdoptionServerConfig {
            tls_enabled: false,
            web_port: 3000,
            hostname: "box".into(),
            cert_pem: None,
            ca_pem: None,
            public_url: None,
        };
        assert_eq!(
            select_adoption_server_url(&config, IpAddr::V4(Ipv4Addr::LOCALHOST)).unwrap(),
            "http://127.0.0.1:3000"
        );
        assert!(
            select_adoption_server_url(&config, IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2))).is_err()
        );
    }

    fn make_ca_pem() -> String {
        generate_cert_with_sans("DNS:localhost,IP:127.0.0.1").0
    }

    struct PlayerListener {
        install: std::path::PathBuf,
        port: u16,
        child: std::process::Child,
    }

    impl Drop for PlayerListener {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_dir_all(&self.install);
        }
    }

    fn start_python_listener() -> PlayerListener {
        let install =
            std::env::temp_dir().join(format!("screentra-adopt-player-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join("client-id"), "ripley-rust-adopt\n").unwrap();
        std::fs::write(
            install.join("client-auth-token"),
            "super-secret-client-token-value\n",
        )
        .unwrap();
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("player-client/scripts/screentra-client-adoption.py");
        let child = Command::new("python3")
            .arg(script)
            .arg("--install-dir")
            .arg(&install)
            .env("RIPLEY_CLIENT_DIR", &install)
            .env("RIPLEY_CLIENT_ID", "ripley-rust-adopt")
            .env("SCREENTRA_ADOPTION_PORT", port.to_string())
            .env("SCREENTRA_ADOPTION_BIND", "127.0.0.1")
            .env("SCREENTRA_DISCOVERY_PORT", &{
                let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
                probe.local_addr().unwrap().port().to_string()
            })
            .env("SCREENTRA_ANNOUNCE_INTERVAL", "60")
            .env("SCREENTRA_ANNOUNCE_TARGET", "127.0.0.1")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start python adoption listener");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        PlayerListener {
            install,
            port,
            child,
        }
    }

    fn player_code(install: &std::path::Path) -> String {
        let raw = std::fs::read_to_string(install.join("adoption-state.json")).unwrap();
        let value: Value = serde_json::from_str(&raw).unwrap();
        value["code"].as_str().unwrap().to_string()
    }

    fn player_fingerprint(install: &std::path::Path) -> String {
        let output = Command::new("python3")
            .arg("-c")
            .arg(
                "import importlib.util,sys; from pathlib import Path; \
                 spec=importlib.util.spec_from_file_location('a', sys.argv[1]); \
                 m=importlib.util.module_from_spec(spec); spec.loader.exec_module(m); \
                 print(m.ensure_identity_key(sys.argv[2])[1])",
            )
            .arg(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("player-client/scripts/screentra-client-adoption.py"),
            )
            .arg(install)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    #[tokio::test]
    async fn rust_adopter_interops_with_python_listener_on_right_code() {
        let player = start_python_listener();
        let code = player_code(&player.install);
        let fingerprint = player_fingerprint(&player.install);
        let ca_pem = make_ca_pem();
        let payload = AdoptionPayload {
            server_url: "https://localhost:3000".into(),
            ca_sha256: ca_sha256_hex(&ca_pem),
            ca_pem,
            servers: vec![
                "https://localhost:3000".into(),
                "https://standby.example:3000".into(),
            ],
            site: Some("HQ".into()),
            building: Some("West".into()),
        };
        let target = AdoptionTarget {
            client_id: "ripley-rust-adopt".into(),
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            adoption_port: player.port,
            pubkey_fingerprint: fingerprint,
        };
        let result = adopt_player(&target, &code, &payload).await.unwrap();
        assert_eq!(result.client_id, "ripley-rust-adopt");
        let server = std::fs::read_to_string(player.install.join("server")).unwrap();
        assert_eq!(server.trim(), "https://localhost:3000");
        let stored: Value = serde_json::from_str(
            &std::fs::read_to_string(player.install.join("servers.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            stored["servers"],
            serde_json::json!(["https://localhost:3000", "https://standby.example:3000"])
        );
        let leftovers: Vec<_> = std::fs::read_dir(&player.install)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".servers.json.")
            })
            .collect();
        assert!(leftovers.is_empty(), "servers.json must be written atomically");
        assert_eq!(
            std::fs::read_to_string(player.install.join("site"))
                .unwrap()
                .trim(),
            "HQ"
        );
        assert_eq!(
            std::fs::read_to_string(player.install.join("building"))
                .unwrap()
                .trim(),
            "West"
        );
        assert!(player
            .install
            .join("screentra-cast-signage-ca.crt")
            .exists());
        assert!(!player.install.join("adoption-state.json").exists());
        let token = std::fs::read_to_string(player.install.join("client-auth-token")).unwrap();
        assert!(token.contains("super-secret-client-token-value"));
    }

    #[tokio::test]
    async fn rust_adopter_maps_wrong_code_and_lockout() {
        let player = start_python_listener();
        let fingerprint = player_fingerprint(&player.install);
        let ca_pem = make_ca_pem();
        let payload = AdoptionPayload {
            server_url: "https://localhost:3000".into(),
            ca_sha256: ca_sha256_hex(&ca_pem),
            ca_pem,
            servers: vec!["https://localhost:3000".into()],
            site: None,
            building: None,
        };
        let target = AdoptionTarget {
            client_id: "ripley-rust-adopt".into(),
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            adoption_port: player.port,
            pubkey_fingerprint: fingerprint,
        };
        async fn adopt_until_settled(
            target: &AdoptionTarget,
            code: &str,
            payload: &AdoptionPayload,
        ) -> AdoptionError {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match adopt_player(target, code, payload).await {
                    Err(AdoptionError::Busy) if Instant::now() < deadline => {
                        tokio::time::sleep(Duration::from_millis(40)).await;
                    }
                    Err(error) => return error,
                    Ok(_) => panic!("unexpected adoption success with code {code}"),
                }
            }
        }

        let real = player_code(&player.install);
        let wrong = if real == "000000" { "000001" } else { "000000" };
        let err = adopt_until_settled(&target, wrong, &payload).await;
        assert_eq!(err, AdoptionError::ConfirmFailed);

        for _ in 0..4 {
            let current = player_code(&player.install);
            let guess = if current == "000000" {
                "000001"
            } else {
                "000000"
            };
            let again = adopt_until_settled(&target, guess, &payload).await;
            assert_eq!(again, AdoptionError::ConfirmFailed);
        }
        let locked = adopt_until_settled(&target, "000002", &payload).await;
        assert_eq!(locked, AdoptionError::Paused);
        assert!(!player.install.join("server").exists());
    }

    #[test]
    fn chacha_roundtrip_matches_python_vector() {
        let script = r#"
import importlib.util, sys
spec = importlib.util.spec_from_file_location('a', sys.argv[1])
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
key = bytes.fromhex(sys.argv[2])
nonce = bytes.fromhex(sys.argv[3])
ct = m.chacha20_poly1305_encrypt(key, nonce, b'{"ok":true}', b'SCREENTRA_CLIENT_ADOPTION_V1')
print(ct.hex())
"#;
        let key = [7u8; 32];
        let nonce = aead_nonce(1, 0);
        let output = Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("player-client/scripts/screentra-client-adoption.py"),
            )
            .arg(hex_encode(&key))
            .arg(hex_encode(&nonce))
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        let python_ct = String::from_utf8(output.stdout).unwrap().trim().to_string();
        let mut channel = AeadChannel::new(key, key);
        // Force send counter 0 / direction 1 by encrypting with the same key.
        let rust_ct = channel.encrypt(b"{\"ok\":true}").unwrap();
        assert_eq!(hex_encode(&rust_ct), python_ct);
    }

    #[allow(dead_code)]
    fn _keep_write() {
        let _ = std::io::stdout().write_all(b"");
    }
}
