use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

pub const DISCOVERY_PORT: u16 = 3911;
pub const DISCOVERY_PROTOCOL: &str = "screentra-cast-discovery-v1";
pub const DISCOVERY_REQUEST: &[u8] = b"SCREENTRA_CAST_DISCOVER_V1";
pub const CLIENT_ANNOUNCE_PROTOCOL: &str = "SCREENTRA_CLIENT_ANNOUNCE_V1";
/// Maximum accepted `SCREENTRA_CLIENT_ANNOUNCE_V1` datagram size.
pub const MAX_ANNOUNCE_DATAGRAM_BYTES: usize = 2048;
/// Drop discovered clients that have not announced for this long.
pub const DISCOVERED_CLIENT_TTL: Duration = Duration::from_secs(60);
/// Hard cap on in-memory discovered-client rows, including dismissed ones.
pub const MAX_DISCOVERED_CLIENTS: usize = 256;
const MAX_PUBLISHED_CA_BYTES: usize = 128 * 1024;
const MAX_CLIENT_ID_CHARS: usize = 256;
const MAX_HOSTNAME_CHARS: usize = 255;
const MAX_CLIENT_VERSION_CHARS: usize = 64;
const FINGERPRINT_HEX_LEN: usize = 64;
const NONCE_HEX_LEN: usize = 32;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryResponse {
    pub protocol: String,
    pub server_name: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ca_pem_b64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ca_sha256: Option<String>,
}

/// Validated `SCREENTRA_CLIENT_ANNOUNCE_V1` fields from one UDP datagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientAnnounce {
    pub client_id: String,
    pub hostname: String,
    pub adoption_port: u16,
    pub client_version: String,
    pub pubkey_fingerprint: String,
    pub nonce: String,
}

/// One discovered player as returned by `GET /api/clients/discovered`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DiscoveredClientInfo {
    pub client_id: String,
    pub ip: String,
    pub hostname: String,
    pub adoption_port: u16,
    pub client_version: String,
    pub pubkey_fingerprint: String,
    pub nonce: String,
    pub first_seen: String,
    pub last_seen: String,
    pub last_seen_age_seconds: u64,
}

#[derive(Debug, Clone)]
struct DiscoveredClientEntry {
    client_id: String,
    ip: IpAddr,
    hostname: String,
    adoption_port: u16,
    client_version: String,
    pubkey_fingerprint: String,
    nonce: String,
    first_seen_at: DateTime<Utc>,
    last_seen_at: DateTime<Utc>,
    last_seen_instant: Instant,
    dismissed: bool,
}

/// Shared in-memory table of unadopted players heard on UDP 3911.
///
/// Entries expire [`DISCOVERED_CLIENT_TTL`] after `last_seen`. Dismiss hides a
/// `client_id` from the admin list while that player keeps announcing, even
/// though each datagram carries a fresh nonce. The dismiss is dropped with the
/// entry on expiry, so a later announcement after silence is shown again.
#[derive(Debug, Default)]
pub struct DiscoveredClients {
    inner: Mutex<HashMap<String, DiscoveredClientEntry>>,
}

impl DiscoveredClients {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, announce: ClientAnnounce, ip: IpAddr) {
        self.record_at(announce, ip, Instant::now(), Utc::now());
    }

    pub fn record_at(
        &self,
        announce: ClientAnnounce,
        ip: IpAddr,
        now: Instant,
        now_utc: DateTime<Utc>,
    ) {
        let mut table = self.lock_table();
        evict_expired_locked(&mut table, now);
        if let Some(existing) = table.get_mut(&announce.client_id) {
            existing.ip = ip;
            existing.hostname = announce.hostname;
            existing.adoption_port = announce.adoption_port;
            existing.client_version = announce.client_version;
            existing.pubkey_fingerprint = announce.pubkey_fingerprint;
            existing.nonce = announce.nonce;
            existing.last_seen_at = now_utc;
            existing.last_seen_instant = now;
            return;
        }
        if table.len() >= MAX_DISCOVERED_CLIENTS {
            log::debug!(
                "dropping discovered client {}: table is at the {}-entry bound",
                announce.client_id,
                MAX_DISCOVERED_CLIENTS
            );
            return;
        }
        table.insert(
            announce.client_id.clone(),
            DiscoveredClientEntry {
                client_id: announce.client_id,
                ip,
                hostname: announce.hostname,
                adoption_port: announce.adoption_port,
                client_version: announce.client_version,
                pubkey_fingerprint: announce.pubkey_fingerprint,
                nonce: announce.nonce,
                first_seen_at: now_utc,
                last_seen_at: now_utc,
                last_seen_instant: now,
                dismissed: false,
            },
        );
    }

    /// Hide `client_id` from [`Self::list_visible`] until the entry expires.
    ///
    /// Returns `false` when the id is unknown or already expired.
    pub fn dismiss(&self, client_id: &str) -> bool {
        self.dismiss_at(client_id, Instant::now())
    }

    pub fn dismiss_at(&self, client_id: &str, now: Instant) -> bool {
        let mut table = self.lock_table();
        evict_expired_locked(&mut table, now);
        match table.get_mut(client_id) {
            Some(entry) => {
                entry.dismissed = true;
                true
            }
            None => false,
        }
    }

    /// Look up one discovered player, including dismissed rows that have not expired.
    pub fn get(&self, client_id: &str) -> Option<DiscoveredClientInfo> {
        self.get_at(client_id, Instant::now(), Utc::now())
    }

    pub fn get_at(
        &self,
        client_id: &str,
        now: Instant,
        now_utc: DateTime<Utc>,
    ) -> Option<DiscoveredClientInfo> {
        let mut table = self.lock_table();
        evict_expired_locked(&mut table, now);
        table.get(client_id).map(|entry| entry.to_info(now_utc))
    }

    /// Active, non-dismissed discovered clients, newest `last_seen` first.
    pub fn list_visible(&self) -> Vec<DiscoveredClientInfo> {
        self.list_visible_at(Instant::now(), Utc::now())
    }

    pub fn list_visible_at(
        &self,
        now: Instant,
        now_utc: DateTime<Utc>,
    ) -> Vec<DiscoveredClientInfo> {
        let mut table = self.lock_table();
        evict_expired_locked(&mut table, now);
        let mut rows: Vec<DiscoveredClientInfo> = table
            .values()
            .filter(|entry| !entry.dismissed)
            .map(|entry| entry.to_info(now_utc))
            .collect();
        rows.sort_by(|left, right| {
            right
                .last_seen
                .cmp(&left.last_seen)
                .then_with(|| left.client_id.cmp(&right.client_id))
        });
        rows
    }

    #[cfg(test)]
    pub fn tracked_len_at(&self, now: Instant) -> usize {
        let mut table = self.lock_table();
        evict_expired_locked(&mut table, now);
        table.len()
    }

    fn lock_table(&self) -> std::sync::MutexGuard<'_, HashMap<String, DiscoveredClientEntry>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl DiscoveredClientEntry {
    fn to_info(&self, now_utc: DateTime<Utc>) -> DiscoveredClientInfo {
        let age = now_utc
            .signed_duration_since(self.last_seen_at)
            .to_std()
            .unwrap_or(Duration::ZERO)
            .as_secs();
        DiscoveredClientInfo {
            client_id: self.client_id.clone(),
            ip: self.ip.to_string(),
            hostname: self.hostname.clone(),
            adoption_port: self.adoption_port,
            client_version: self.client_version.clone(),
            pubkey_fingerprint: self.pubkey_fingerprint.clone(),
            nonce: self.nonce.clone(),
            first_seen: self.first_seen_at.to_rfc3339(),
            last_seen: self.last_seen_at.to_rfc3339(),
            last_seen_age_seconds: age,
        }
    }
}

fn evict_expired_locked(table: &mut HashMap<String, DiscoveredClientEntry>, now: Instant) {
    table.retain(|_, entry| {
        now.saturating_duration_since(entry.last_seen_instant) < DISCOVERED_CLIENT_TTL
    });
}

pub fn is_discovery_request(payload: &[u8]) -> bool {
    std::str::from_utf8(payload)
        .map(str::trim)
        .map(|value| value == std::str::from_utf8(DISCOVERY_REQUEST).unwrap())
        .unwrap_or(false)
}

/// Parse and strictly validate one `SCREENTRA_CLIENT_ANNOUNCE_V1` datagram.
///
/// Malformed, oversized, or schema-invalid payloads return `None` and must be
/// dropped by the caller.
pub fn parse_client_announce(payload: &[u8]) -> Option<ClientAnnounce> {
    if payload.is_empty() || payload.len() > MAX_ANNOUNCE_DATAGRAM_BYTES {
        return None;
    }
    let text = std::str::from_utf8(payload).ok()?;
    let value = parse_json_object_rejecting_duplicates(text)?;
    let object = value.as_object()?;
    if object.len() != 7 {
        return None;
    }
    let protocol = json_string(object, "protocol")?;
    if protocol != CLIENT_ANNOUNCE_PROTOCOL {
        return None;
    }
    let client_id = json_string(object, "client_id")?;
    if !valid_client_id(client_id) {
        return None;
    }
    let hostname = json_string(object, "hostname")?;
    if !valid_hostname(hostname) {
        return None;
    }
    let adoption_port = json_port(object, "adoption_port")?;
    let client_version = json_string(object, "client_version")?;
    if !valid_client_version(client_version) {
        return None;
    }
    let pubkey_fingerprint = json_string(object, "pubkey_fingerprint")?;
    if !is_lowercase_hex(pubkey_fingerprint, FINGERPRINT_HEX_LEN) {
        return None;
    }
    let nonce = json_string(object, "nonce")?;
    if !is_lowercase_hex(nonce, NONCE_HEX_LEN) {
        return None;
    }
    Some(ClientAnnounce {
        client_id: client_id.to_string(),
        hostname: hostname.to_string(),
        adoption_port,
        client_version: client_version.to_string(),
        pubkey_fingerprint: pubkey_fingerprint.to_string(),
        nonce: nonce.to_string(),
    })
}

fn parse_json_object_rejecting_duplicates(text: &str) -> Option<Value> {
    let mut deserializer = serde_json::Deserializer::from_str(text);
    let value = UniqueJson::deserialize(&mut deserializer).ok()?.0;
    deserializer.end().ok()?;
    value.as_object()?;
    Some(value)
}

struct UniqueJson(Value);

impl<'de> Deserialize<'de> for UniqueJson {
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

fn json_string<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key)?.as_str()
}

fn json_port(object: &Map<String, Value>, key: &str) -> Option<u16> {
    let number = object.get(key)?.as_u64()?;
    let port = u16::try_from(number).ok()?;
    (1..=65535).contains(&port).then_some(port)
}

fn valid_client_id(value: &str) -> bool {
    let chars = value.chars().count();
    (1..=MAX_CLIENT_ID_CHARS).contains(&chars) && !value.chars().any(|ch| ch.is_control())
}

fn valid_hostname(value: &str) -> bool {
    let chars = value.chars().count();
    (1..=MAX_HOSTNAME_CHARS).contains(&chars) && !value.chars().any(|ch| ch.is_control())
}

fn valid_client_version(value: &str) -> bool {
    let chars = value.chars().count();
    (1..=MAX_CLIENT_VERSION_CHARS).contains(&chars) && !value.chars().any(|ch| ch.is_control())
}

fn is_lowercase_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Classify one datagram: reply to installers, record a client announce, or drop.
pub fn handle_discovery_datagram(
    payload: &[u8],
    peer: SocketAddr,
    web_port: u16,
    tls_enabled: bool,
    server_name: &str,
    ca_pem: Option<&str>,
    discovered: &DiscoveredClients,
) -> Option<Vec<u8>> {
    if is_discovery_request(payload) {
        let response = build_response(peer, web_port, tls_enabled, server_name, ca_pem);
        return serde_json::to_vec(&response).ok();
    }
    if let Some(announce) = parse_client_announce(payload) {
        discovered.record(announce, peer.ip());
    }
    None
}

pub fn build_response(
    peer: SocketAddr,
    web_port: u16,
    tls_enabled: bool,
    server_name: &str,
    ca_pem: Option<&str>,
) -> DiscoveryResponse {
    let host = match peer.ip() {
        std::net::IpAddr::V4(value) => value.to_string(),
        std::net::IpAddr::V6(value) => format!("[{value}]"),
    };
    let ca = if tls_enabled {
        ca_pem
            .filter(|value| !value.trim().is_empty())
            .map(|value| {
                let encoded = BASE64.encode(value.as_bytes());
                let digest = Sha256::digest(value.as_bytes());
                (encoded, hex_digest(&digest))
            })
    } else {
        None
    };
    DiscoveryResponse {
        protocol: DISCOVERY_PROTOCOL.to_string(),
        server_name: server_name.to_string(),
        url: format!(
            "{}://{host}:{web_port}",
            if tls_enabled { "https" } else { "http" }
        ),
        ca_pem_b64: ca.as_ref().map(|value| value.0.clone()),
        ca_sha256: ca.map(|value| value.1),
    }
}

pub fn load_published_ca(cert_path: Option<&str>) -> Option<String> {
    let mut candidates = Vec::new();
    if let Ok(path) = std::env::var("SIGNAGE_TLS_CA") {
        candidates.push(std::path::PathBuf::from(path));
    }
    if let Some(cert_path) = cert_path {
        if let Some(parent) = std::path::Path::new(cert_path).parent() {
            candidates.push(parent.join("screentra-cast-signage-ca.crt"));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("certs/screentra-cast-signage-ca.crt"));
            candidates.push(parent.join("static/install/screentra-cast-signage-ca.crt"));
            if let Some(root) = parent.parent() {
                candidates.push(root.join("certs/screentra-cast-signage-ca.crt"));
                candidates.push(root.join("static/install/screentra-cast-signage-ca.crt"));
            }
        }
    }
    candidates.push(std::path::PathBuf::from(
        "certs/screentra-cast-signage-ca.crt",
    ));
    candidates.push(std::path::PathBuf::from(
        "static/install/screentra-cast-signage-ca.crt",
    ));
    candidates.into_iter().find_map(|path| {
        let value = read_bounded_text(&path, MAX_PUBLISHED_CA_BYTES)?;
        value.contains("BEGIN CERTIFICATE").then_some(value)
    })
}

fn read_bounded_text(path: &std::path::Path, maximum: usize) -> Option<String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path).ok()?;
    let mut bytes = Vec::new();
    file.take((maximum as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > maximum {
        return None;
    }
    String::from_utf8(bytes).ok()
}

pub async fn run_server(
    web_port: u16,
    tls_enabled: bool,
    server_name: String,
    ca_pem: Option<String>,
    discovered: Arc<DiscoveredClients>,
) -> std::io::Result<()> {
    run_server_on(
        DISCOVERY_PORT,
        web_port,
        tls_enabled,
        server_name,
        ca_pem,
        discovered,
    )
    .await
}

pub async fn run_server_on(
    bind_port: u16,
    web_port: u16,
    tls_enabled: bool,
    server_name: String,
    ca_pem: Option<String>,
    discovered: Arc<DiscoveredClients>,
) -> std::io::Result<()> {
    let socket = UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, bind_port)).await?;
    // One extra byte so a datagram larger than the announce bound can be detected.
    let mut buffer = vec![0_u8; MAX_ANNOUNCE_DATAGRAM_BYTES + 1];
    log::info!("LAN discovery listener active on 0.0.0.0:{}", bind_port);
    loop {
        let (length, peer) = socket.recv_from(&mut buffer).await?;
        if length > MAX_ANNOUNCE_DATAGRAM_BYTES {
            continue;
        }
        let Some(payload) = handle_discovery_datagram(
            &buffer[..length],
            peer,
            web_port,
            tls_enabled,
            &server_name,
            ca_pem.as_deref(),
            discovered.as_ref(),
        ) else {
            continue;
        };
        if let Err(error) = socket.send_to(&payload, peer).await {
            log::debug!("could not send LAN discovery response to {peer}: {error}");
        }
    }
}

fn hex_digest(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    fn sample_announce_json() -> String {
        serde_json::json!({
            "protocol": CLIENT_ANNOUNCE_PROTOCOL,
            "client_id": "ripley-display-01",
            "hostname": "display-01",
            "adoption_port": 3912,
            "client_version": "0.1.22-rc.24",
            "pubkey_fingerprint": "a".repeat(64),
            "nonce": "b".repeat(32),
        })
        .to_string()
    }

    fn sample_announce() -> ClientAnnounce {
        parse_client_announce(sample_announce_json().as_bytes()).expect("sample announce")
    }

    #[test]
    fn builds_https_discovery_response_for_ipv4_peer() {
        let response = build_response(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 42)), 45678),
            3000,
            true,
            "Screentra Cast",
            Some("-----BEGIN CERTIFICATE-----\nCA\n-----END CERTIFICATE-----\n"),
        );

        assert_eq!(response.protocol, DISCOVERY_PROTOCOL);
        assert_eq!(response.server_name, "Screentra Cast");
        assert_eq!(response.url, "https://10.0.0.42:3000");
        assert!(response.ca_pem_b64.is_some());
        let ca = BASE64
            .decode(response.ca_pem_b64.as_deref().unwrap())
            .unwrap();
        let digest = Sha256::digest(ca);
        assert_eq!(
            response.ca_sha256.as_deref(),
            Some(hex_digest(&digest).as_str())
        );
    }

    #[test]
    fn builds_plain_http_response_without_publishing_trust_material() {
        let response = build_response(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1234),
            3000,
            false,
            "Test",
            Some("not used"),
        );

        assert_eq!(response.url, "http://127.0.0.1:3000");
        assert!(response.ca_pem_b64.is_none());
        assert!(response.ca_sha256.is_none());
    }

    #[test]
    fn bounded_ca_reader_rejects_oversized_files() {
        let path =
            std::env::temp_dir().join(format!("screentra-discovery-ca-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, vec![b'x'; 17]).unwrap();
        assert!(read_bounded_text(&path, 16).is_none());
        let expected = "x".repeat(17);
        assert_eq!(
            read_bounded_text(&path, 17).as_deref(),
            Some(expected.as_str())
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn rejects_untrusted_or_malformed_discovery_requests() {
        assert!(is_discovery_request(DISCOVERY_REQUEST));
        assert!(is_discovery_request(b" SCREENTRA_CAST_DISCOVER_V1\n"));
        assert!(!is_discovery_request(b"SCREENTRA_CAST_DISCOVER_V0"));
        assert!(!is_discovery_request(b"SCREENTRA_CAST_DISCOVER_V1 extra"));
    }

    #[test]
    fn parses_valid_client_announce_payload() {
        let parsed = parse_client_announce(sample_announce_json().as_bytes()).unwrap();
        assert_eq!(parsed.client_id, "ripley-display-01");
        assert_eq!(parsed.hostname, "display-01");
        assert_eq!(parsed.adoption_port, 3912);
        assert_eq!(parsed.client_version, "0.1.22-rc.24");
        assert_eq!(parsed.pubkey_fingerprint, "a".repeat(64));
        assert_eq!(parsed.nonce, "b".repeat(32));
    }

    #[test]
    fn rejects_malformed_or_out_of_range_client_announces() {
        let valid = sample_announce_json();
        assert!(parse_client_announce(valid.as_bytes()).is_some());
        assert!(parse_client_announce(b"").is_none());
        assert!(parse_client_announce(b"not-json").is_none());
        assert!(parse_client_announce(&[0xff, 0xfe, 0xfd]).is_none());
        assert!(parse_client_announce(&vec![b'x'; MAX_ANNOUNCE_DATAGRAM_BYTES + 1]).is_none());

        let mut extra = serde_json::from_str::<Value>(&valid).unwrap();
        extra["adoption_code"] = Value::String("123456".into());
        assert!(parse_client_announce(extra.to_string().as_bytes()).is_none());

        let mut missing = serde_json::from_str::<Value>(&valid).unwrap();
        missing.as_object_mut().unwrap().remove("nonce");
        assert!(parse_client_announce(missing.to_string().as_bytes()).is_none());

        let duplicate = r#"{"protocol":"SCREENTRA_CLIENT_ANNOUNCE_V1","client_id":"ripley-display-01","hostname":"display-01","adoption_port":3912,"client_version":"0.1.22-rc.24","pubkey_fingerprint":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","nonce":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","nonce":"cccccccccccccccccccccccccccccccc"}"#;
        assert!(parse_client_announce(duplicate.as_bytes()).is_none());

        let mut bad_protocol = serde_json::from_str::<Value>(&valid).unwrap();
        bad_protocol["protocol"] = Value::String("SCREENTRA_CLIENT_ANNOUNCE_V0".into());
        assert!(parse_client_announce(bad_protocol.to_string().as_bytes()).is_none());

        let mut empty_id = serde_json::from_str::<Value>(&valid).unwrap();
        empty_id["client_id"] = Value::String(String::new());
        assert!(parse_client_announce(empty_id.to_string().as_bytes()).is_none());

        let mut long_id = serde_json::from_str::<Value>(&valid).unwrap();
        long_id["client_id"] = Value::String("x".repeat(MAX_CLIENT_ID_CHARS + 1));
        assert!(parse_client_announce(long_id.to_string().as_bytes()).is_none());

        let mut bad_port = serde_json::from_str::<Value>(&valid).unwrap();
        bad_port["adoption_port"] = Value::from(0);
        assert!(parse_client_announce(bad_port.to_string().as_bytes()).is_none());

        let mut float_port = serde_json::from_str::<Value>(&valid).unwrap();
        float_port["adoption_port"] = Value::from(3912.5);
        assert!(parse_client_announce(float_port.to_string().as_bytes()).is_none());

        let mut upper_fp = serde_json::from_str::<Value>(&valid).unwrap();
        upper_fp["pubkey_fingerprint"] = Value::String("A".repeat(64));
        assert!(parse_client_announce(upper_fp.to_string().as_bytes()).is_none());

        let mut short_nonce = serde_json::from_str::<Value>(&valid).unwrap();
        short_nonce["nonce"] = Value::String("b".repeat(31));
        assert!(parse_client_announce(short_nonce.to_string().as_bytes()).is_none());

        let mut nan = valid.clone();
        nan = nan.replace("3912", "NaN");
        assert!(parse_client_announce(nan.as_bytes()).is_none());
    }

    #[test]
    fn discovery_request_replies_stay_unchanged_alongside_announces() {
        let discovered = DiscoveredClients::new();
        let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 42)), 45678);
        let reply = handle_discovery_datagram(
            DISCOVERY_REQUEST,
            peer,
            3000,
            true,
            "Screentra Cast",
            Some("-----BEGIN CERTIFICATE-----\nCA\n-----END CERTIFICATE-----\n"),
            &discovered,
        )
        .expect("installer discovery still replies");
        let parsed: DiscoveryResponse = serde_json::from_slice(&reply).unwrap();
        let expected = build_response(
            peer,
            3000,
            true,
            "Screentra Cast",
            Some("-----BEGIN CERTIFICATE-----\nCA\n-----END CERTIFICATE-----\n"),
        );
        assert_eq!(parsed.protocol, expected.protocol);
        assert_eq!(parsed.server_name, expected.server_name);
        assert_eq!(parsed.url, expected.url);
        assert_eq!(parsed.ca_pem_b64, expected.ca_pem_b64);
        assert_eq!(parsed.ca_sha256, expected.ca_sha256);
        assert!(discovered.list_visible().is_empty());

        assert!(handle_discovery_datagram(
            sample_announce_json().as_bytes(),
            peer,
            3000,
            true,
            "Screentra Cast",
            None,
            &discovered,
        )
        .is_none());
        let listed = discovered.list_visible();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].client_id, "ripley-display-01");
        assert_eq!(listed[0].ip, "10.0.0.42");
    }

    #[test]
    fn discovered_clients_expire_sixty_seconds_after_last_seen() {
        let store = DiscoveredClients::new();
        let t0 = Instant::now();
        let utc0 = Utc::now();
        store.record_at(sample_announce(), IpAddr::V4(Ipv4Addr::LOCALHOST), t0, utc0);
        assert_eq!(
            store
                .list_visible_at(t0 + Duration::from_secs(59), utc0)
                .len(),
            1
        );
        assert!(store
            .list_visible_at(t0 + Duration::from_secs(60), utc0)
            .is_empty());
        assert_eq!(store.tracked_len_at(t0 + Duration::from_secs(60)), 0);
    }

    #[test]
    fn discovered_client_table_is_bounded() {
        let store = DiscoveredClients::new();
        let t0 = Instant::now();
        let utc0 = Utc::now();
        for index in 0..MAX_DISCOVERED_CLIENTS {
            let mut announce = sample_announce();
            announce.client_id = format!("client-{index}");
            store.record_at(announce, IpAddr::V4(Ipv4Addr::LOCALHOST), t0, utc0);
        }
        assert_eq!(store.tracked_len_at(t0), MAX_DISCOVERED_CLIENTS);

        let mut overflow = sample_announce();
        overflow.client_id = "client-overflow".into();
        store.record_at(overflow, IpAddr::V4(Ipv4Addr::LOCALHOST), t0, utc0);
        assert_eq!(store.tracked_len_at(t0), MAX_DISCOVERED_CLIENTS);
        assert!(store
            .list_visible_at(t0, utc0)
            .iter()
            .all(|row| row.client_id != "client-overflow"));

        let mut update = sample_announce();
        update.client_id = "client-0".into();
        update.hostname = "renamed".into();
        store.record_at(update, IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9)), t0, utc0);
        let renamed = store
            .list_visible_at(t0, utc0)
            .into_iter()
            .find(|row| row.client_id == "client-0")
            .unwrap();
        assert_eq!(renamed.hostname, "renamed");
        assert_eq!(renamed.ip, "10.0.0.9");
    }

    #[test]
    fn dismiss_hides_until_expiry_even_when_nonce_changes() {
        let store = DiscoveredClients::new();
        let t0 = Instant::now();
        let utc0 = Utc::now();
        store.record_at(sample_announce(), IpAddr::V4(Ipv4Addr::LOCALHOST), t0, utc0);
        assert!(store.dismiss_at("ripley-display-01", t0));
        assert!(store.list_visible_at(t0, utc0).is_empty());
        assert_eq!(store.tracked_len_at(t0), 1);

        let mut again = sample_announce();
        again.nonce = "c".repeat(32);
        store.record_at(
            again,
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            t0 + Duration::from_secs(5),
            utc0,
        );
        assert!(
            store
                .list_visible_at(t0 + Duration::from_secs(5), utc0)
                .is_empty(),
            "continued announcements keep a dismissed client hidden"
        );

        let later = t0 + Duration::from_secs(5) + DISCOVERED_CLIENT_TTL;
        assert_eq!(store.tracked_len_at(later), 0);
        store.record_at(
            sample_announce(),
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            later,
            utc0,
        );
        let listed = store.list_visible_at(later, utc0);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].client_id, "ripley-display-01");
        assert!(!store.dismiss_at("missing-client", later));
    }

    #[tokio::test]
    async fn udp_listener_answers_discover_and_records_announces() {
        let discovered = Arc::new(DiscoveredClients::new());
        let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let store = discovered.clone();
        let server = tokio::spawn(async move {
            let _ = run_server_on(port, 3000, false, "Test Server".into(), None, store).await;
        });
        tokio::time::sleep(Duration::from_millis(50)).await;

        let client = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client
            .send_to(DISCOVERY_REQUEST, ("127.0.0.1", port))
            .await
            .unwrap();
        let mut buffer = [0_u8; 2048];
        let (length, _) =
            tokio::time::timeout(Duration::from_secs(2), client.recv_from(&mut buffer))
                .await
                .expect("discovery reply timeout")
                .unwrap();
        let reply: DiscoveryResponse = serde_json::from_slice(&buffer[..length]).unwrap();
        assert_eq!(reply.protocol, DISCOVERY_PROTOCOL);
        assert_eq!(reply.url, "http://127.0.0.1:3000");

        client
            .send_to(sample_announce_json().as_bytes(), ("127.0.0.1", port))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let listed = discovered.list_visible();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].hostname, "display-01");
        server.abort();
    }

    fn pin_test_auth() {
        static PATH: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        let path = PATH.get_or_init(|| {
            let path = std::env::temp_dir().join(format!(
                "screentra-discovery-signing-{}.key",
                std::process::id()
            ));
            if !path.exists() {
                let mut bytes = [0u8; 32];
                ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
                    .unwrap();
                std::fs::write(
                    &path,
                    format!(
                        "{}\n",
                        base64::Engine::encode(
                            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                            bytes
                        )
                    ),
                )
                .unwrap();
            }
            path
        });
        std::env::set_var("SIGNAGE_SIGNING_KEY_FILE", path);
        std::env::set_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD", "1");
    }

    async fn session_for(
        repo: &crate::api::ClientRepository,
        username: &str,
        role: &str,
    ) -> String {
        let auth = crate::auth::AuthState::from_env();
        let token = auth.issue_for(username, role);
        let now = chrono::Utc::now().to_rfc3339();
        crate::interactive_data::x(
            repo,
            "INSERT INTO users (id, username, display_name, role, password_hash, active, created_at, updated_at) VALUES (?1, ?2, ?2, ?3, 'x', true, ?4, ?4)",
            &[
                crate::interactive_data::DVal::t(username),
                crate::interactive_data::DVal::t(username),
                crate::interactive_data::DVal::t(role),
                crate::interactive_data::DVal::t(&now),
            ],
        )
        .await
        .unwrap();
        crate::interactive_data::x(
            repo,
            "INSERT INTO sessions (token, username, expires_at, revoked) VALUES (?1, ?2, ?3, false)",
            &[
                crate::interactive_data::DVal::t(&token),
                crate::interactive_data::DVal::t(username),
                crate::interactive_data::DVal::i(chrono::Utc::now().timestamp() + 3600),
            ],
        )
        .await
        .unwrap();
        token
    }

    async fn http_json(
        app: &axum::Router,
        method: &str,
        uri: &str,
        token: Option<&str>,
    ) -> (axum::http::StatusCode, serde_json::Value) {
        use axum::body::{to_bytes, Body};
        use tower::ServiceExt;
        let mut builder = axum::http::Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        let response = app
            .clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, value)
    }

    fn record_sample(store: &DiscoveredClients, client_id: &str, hostname: &str) {
        let mut announce = sample_announce();
        announce.client_id = client_id.to_string();
        announce.hostname = hostname.to_string();
        store.record(announce, IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3)));
    }

    #[tokio::test]
    async fn discovered_client_http_endpoints_require_manage_clients() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        record_sample(
            state.discovered_clients().as_ref(),
            "ripley-http-1",
            "lobby-display",
        );
        let repo = state.client_repository();
        let admin = session_for(&repo, "disc-admin", "admin").await;
        let operator = session_for(&repo, "disc-operator", "operator").await;
        let viewer = session_for(&repo, "disc-viewer", "viewer").await;
        let app = crate::api::router(state);

        let (status, _) = http_json(&app, "GET", "/api/clients/discovered", None).await;
        assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);

        for token in [&operator, &viewer] {
            let (status, _) = http_json(&app, "GET", "/api/clients/discovered", Some(token)).await;
            assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
            let (status, _) = http_json(
                &app,
                "POST",
                "/api/clients/discovered/ripley-http-1/dismiss",
                Some(token),
            )
            .await;
            assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
        }

        let (status, listed) =
            http_json(&app, "GET", "/api/clients/discovered", Some(&admin)).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{listed}");
        let rows = listed["clients"].as_array().expect("discovered list");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["client_id"], "ripley-http-1");
        assert_eq!(rows[0]["hostname"], "lobby-display");
        assert_eq!(rows[0]["ip"], "10.1.2.3");
        assert_eq!(rows[0]["client_version"], "0.1.22-rc.24");
        assert!(rows[0]["last_seen_age_seconds"].as_u64().is_some());

        let (status, dismissed) = http_json(
            &app,
            "POST",
            "/api/clients/discovered/ripley-http-1/dismiss",
            Some(&admin),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{dismissed}");
        assert_eq!(dismissed["ok"], true);
        assert_eq!(dismissed["dismissed"], true);

        let (status, listed) =
            http_json(&app, "GET", "/api/clients/discovered", Some(&admin)).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{listed}");
        assert_eq!(listed["clients"].as_array().unwrap().len(), 0);

        let (status, _) = http_json(
            &app,
            "POST",
            "/api/clients/discovered/missing-client/dismiss",
            Some(&admin),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn discovered_list_excludes_client_ids_already_in_the_clients_table() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let enrolled_id = format!("enrolled-{}", uuid::Uuid::new_v4().simple());
        record_sample(
            state.discovered_clients().as_ref(),
            &enrolled_id,
            "already-there",
        );
        record_sample(
            state.discovered_clients().as_ref(),
            "ripley-unadopted",
            "fresh-display",
        );
        let repo = state.client_repository();
        let admin = session_for(&repo, "disc-admin-enrolled", "admin").await;
        let app = crate::api::router(state.clone());

        use axum::body::{to_bytes, Body};
        use tower::ServiceExt;
        let payload = serde_json::json!({
            "client_id": enrolled_id,
            "hostname": "already-there",
            "address": "10.1.2.3",
            "client_agent": true,
            "client_auth_token": "e".repeat(32),
        });
        let response = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/clients/register")
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let _ = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();

        let (status, listed) =
            http_json(&app, "GET", "/api/clients/discovered", Some(&admin)).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{listed}");
        let ids: Vec<&str> = listed["clients"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["client_id"].as_str().unwrap())
            .collect();
        assert!(!ids.contains(&enrolled_id.as_str()), "{listed}");
        assert!(ids.contains(&"ripley-unadopted"), "{listed}");
    }

    async fn http_json_body(
        app: &axum::Router,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<&str>,
    ) -> (axum::http::StatusCode, serde_json::Value) {
        use axum::body::{to_bytes, Body};
        use tower::ServiceExt;
        let mut builder = axum::http::Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        if body.is_some() {
            builder = builder.header("content-type", "application/json");
        }
        let response = app
            .clone()
            .oneshot(
                builder
                    .body(Body::from(body.unwrap_or("").to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, value)
    }

    fn test_ca_pem() -> String {
        let dir = std::env::temp_dir().join(format!("screentra-adopt-http-ca-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cert = dir.join("ca.crt");
        let key = dir.join("ca.key");
        let status = std::process::Command::new("openssl")
            .args([
                "req", "-x509", "-newkey", "rsa:2048", "-keyout", key.to_str().unwrap(),
                "-out", cert.to_str().unwrap(), "-days", "1", "-nodes", "-subj", "/CN=Adopt Test CA",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        let pem = std::fs::read_to_string(&cert).unwrap();
        let _ = std::fs::remove_dir_all(dir);
        pem
    }

    fn configure_loopback_adoption(state: &crate::api::RuntimeState, ca_pem: &str) {
        state.configure_adoption(crate::adoption::AdoptionServerConfig {
            tls_enabled: false,
            web_port: 3000,
            hostname: "localhost".into(),
            cert_pem: None,
            ca_pem: Some(ca_pem.to_string()),
            public_url: None,
        });
    }

    struct LivePlayer {
        install: std::path::PathBuf,
        port: u16,
        child: std::process::Child,
        fingerprint: String,
        client_id: String,
    }

    impl Drop for LivePlayer {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_dir_all(&self.install);
        }
    }

    fn start_live_player(client_id: &str) -> LivePlayer {
        let install = std::env::temp_dir().join(format!(
            "screentra-adopt-http-player-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join("client-id"), format!("{client_id}\n")).unwrap();
        std::fs::write(install.join("client-auth-token"), format!("{}\n", "t".repeat(32))).unwrap();
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("player-client/scripts/screentra-client-adoption.py");
        let child = std::process::Command::new("python3")
            .arg(&script)
            .arg("--install-dir")
            .arg(&install)
            .env("RIPLEY_CLIENT_DIR", &install)
            .env("RIPLEY_CLIENT_ID", client_id)
            .env("SCREENTRA_ADOPTION_PORT", port.to_string())
            .env("SCREENTRA_ADOPTION_BIND", "127.0.0.1")
            .env("SCREENTRA_DISCOVERY_PORT", &{
                let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
                probe.local_addr().unwrap().port().to_string()
            })
            .env("SCREENTRA_ANNOUNCE_INTERVAL", "60")
            .env("SCREENTRA_ANNOUNCE_TARGET", "127.0.0.1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        let output = std::process::Command::new("python3")
            .arg("-c")
            .arg(
                "import importlib.util,sys; spec=importlib.util.spec_from_file_location('a', sys.argv[1]); \
                 m=importlib.util.module_from_spec(spec); spec.loader.exec_module(m); \
                 print(m.ensure_identity_key(sys.argv[2])[1])",
            )
            .arg(&script)
            .arg(&install)
            .output()
            .unwrap();
        let fingerprint = String::from_utf8(output.stdout).unwrap().trim().to_string();
        LivePlayer {
            install,
            port,
            child,
            fingerprint,
            client_id: client_id.to_string(),
        }
    }

    fn live_player_code(player: &LivePlayer) -> String {
        let raw = std::fs::read_to_string(player.install.join("adoption-state.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        value["code"].as_str().unwrap().to_string()
    }

    fn record_live_player(store: &DiscoveredClients, player: &LivePlayer) {
        store.record(
            ClientAnnounce {
                client_id: player.client_id.clone(),
                hostname: "adopt-display".into(),
                adoption_port: player.port,
                client_version: "0.1.22-test".into(),
                pubkey_fingerprint: player.fingerprint.clone(),
                nonce: "d".repeat(32),
            },
            IpAddr::V4(Ipv4Addr::LOCALHOST),
        );
    }

    #[tokio::test]
    async fn discovered_list_includes_local_ca_fingerprint() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let ca_pem = test_ca_pem();
        configure_loopback_adoption(&state, &ca_pem);
        let repo = state.client_repository();
        let admin = session_for(&repo, "disc-admin-ca", "admin").await;
        let app = crate::api::router(state);
        let (status, listed) =
            http_json(&app, "GET", "/api/clients/discovered", Some(&admin)).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{listed}");
        let digest = Sha256::digest(ca_pem.as_bytes());
        assert_eq!(listed["ca_sha256"], hex_digest(&digest));
    }

    #[tokio::test]
    async fn discovered_adopt_rejects_bad_code_rate_limit_and_read_only() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        let maint = crate::maintenance::TestGuard::activate();
        let state = crate::test_db::runtime_state().await;
        let ca_pem = test_ca_pem();
        configure_loopback_adoption(&state, &ca_pem);
        record_sample(
            state.discovered_clients().as_ref(),
            "ripley-adopt-guard",
            "guard-display",
        );
        let repo = state.client_repository();
        let admin = session_for(&repo, "disc-admin-adopt", "admin").await;
        let operator = session_for(&repo, "disc-operator-adopt", "operator").await;
        let app = crate::api::router(state.clone());

        let (status, _) = http_json_body(
            &app,
            "POST",
            "/api/clients/discovered/ripley-adopt-guard/adopt",
            Some(&operator),
            Some(r#"{"pairing_code":"123456"}"#),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::FORBIDDEN);

        let (status, body) = http_json_body(
            &app,
            "POST",
            "/api/clients/discovered/ripley-adopt-guard/adopt",
            Some(&admin),
            Some(r#"{"pairing_code":"12"}"#),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");

        maint.enable(Some("adopt"));
        let (status, body) = http_json_body(
            &app,
            "POST",
            "/api/clients/discovered/ripley-adopt-guard/adopt",
            Some(&admin),
            Some(r#"{"pairing_code":"123456"}"#),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["error"], "maintenance_read_only");
        maint.disable();

        for _ in 0..crate::adoption::ADOPT_RATE_LIMIT {
            let _ = http_json_body(
                &app,
                "POST",
                "/api/clients/discovered/ripley-adopt-guard/adopt",
                Some(&admin),
                Some(r#"{"pairing_code":"123456"}"#),
            )
            .await;
        }
        let (status, body) = http_json_body(
            &app,
            "POST",
            "/api/clients/discovered/ripley-adopt-guard/adopt",
            Some(&admin),
            Some(r#"{"pairing_code":"123456"}"#),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::TOO_MANY_REQUESTS, "{body}");

        let events = repo.list_audit_events(50).await.unwrap();
        assert!(
            events.iter().any(|event| event.event_type == "discovered_client_adopt"
                && event.detail.as_deref() == Some("rate_limited")),
            "{events:?}"
        );
        assert!(
            events.iter().any(|event| event.event_type == "discovered_client_adopt"
                && event.detail.as_deref() == Some("invalid_code")),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn discovered_adopt_interops_with_python_and_auto_enrolls_on_register() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let ca_pem = test_ca_pem();
        configure_loopback_adoption(&state, &ca_pem);
        let client_id = format!("ripley-adopt-{}", uuid::Uuid::new_v4().simple());
        let player = start_live_player(&client_id);
        record_live_player(state.discovered_clients().as_ref(), &player);
        let repo = state.client_repository();
        let admin = session_for(&repo, "disc-admin-live-adopt", "admin").await;
        let app = crate::api::router(state.clone());

        let real = live_player_code(&player);
        let wrong = if real == "000000" { "000001" } else { "000000" };
        let (status, body) = http_json_body(
            &app,
            "POST",
            &format!("/api/clients/discovered/{client_id}/adopt"),
            Some(&admin),
            Some(&format!(r#"{{"pairing_code":"{wrong}"}}"#)),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");

        let code = live_player_code(&player);
        let (status, body) = http_json_body(
            &app,
            "POST",
            &format!("/api/clients/discovered/{client_id}/adopt"),
            Some(&admin),
            Some(&format!(
                r#"{{"pairing_code":"{code}","site":"  HQ  ","building":"West"}}"#
            )),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["ok"], true);
        assert_eq!(body["status"], "waiting_for_checkin");
        assert_eq!(body["site"], "HQ");
        assert_eq!(body["building"], "West");
        assert_eq!(body["servers"][0], body["server_url"]);
        assert!(state.adoption().pending.contains(&client_id));
        let pending = state
            .adoption()
            .pending
            .peek_tags(&client_id)
            .expect("pending tags");
        assert_eq!(pending.site.as_deref(), Some("HQ"));
        assert_eq!(pending.building.as_deref(), Some("West"));
        let stored: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(player.install.join("servers.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(stored["servers"][0], body["server_url"]);
        assert_eq!(
            std::fs::read_to_string(player.install.join("server"))
                .unwrap()
                .trim(),
            body["server_url"].as_str().unwrap()
        );
        assert_eq!(
            std::fs::read_to_string(player.install.join("site"))
                .unwrap()
                .trim(),
            "HQ"
        );

        let (status, listed) =
            http_json(&app, "GET", "/api/clients/discovered", Some(&admin)).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{listed}");
        let ids: Vec<&str> = listed["clients"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["client_id"].as_str().unwrap())
            .collect();
        assert!(!ids.contains(&client_id.as_str()), "{listed}");

        use axum::body::{to_bytes, Body};
        use tower::ServiceExt;
        let payload = serde_json::json!({
            "client_id": client_id,
            "hostname": "adopt-display",
            "address": "127.0.0.1",
            "client_agent": true,
            "client_auth_token": "t".repeat(32),
            "site": "Campus",
        });
        let response = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/clients/register")
                    .header("content-type", "application/json")
                    .header("host", "players.example:3000")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let registered: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(registered["enrolled"], true, "{registered}");
        assert_eq!(registered["site"], "HQ", "{registered}");
        assert_eq!(registered["building"], "West", "{registered}");
        assert!(!state.adoption().pending.contains(&client_id));

        let second = serde_json::json!({
            "client_id": client_id,
            "hostname": "adopt-display",
            "address": "127.0.0.1",
            "client_agent": true,
            "client_auth_token": "t".repeat(32),
            "site": "Other",
        });
        let response = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/clients/register")
                    .header("content-type", "application/json")
                    .header("host", "players.example:3000")
                    .body(Body::from(second.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let checked_in: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(checked_in["site"], "HQ", "{checked_in}");
        assert_eq!(checked_in["building"], "West", "{checked_in}");
        assert_eq!(
            checked_in["servers"],
            serde_json::json!(["https://players.example:3000"]),
            "{checked_in}"
        );

        let events = repo.list_audit_events(50).await.unwrap();
        assert!(
            events.iter().any(|event| event.event_type == "discovered_client_adopt"
                && event.outcome == "success"
                && event.target.as_deref() == Some(client_id.as_str())),
            "{events:?}"
        );
        assert!(
            events.iter().any(|event| event.event_type == "discovered_client_adopt"
                && event.detail.as_deref() == Some("confirm_failed")),
            "{events:?}"
        );
        assert!(
            events.iter().any(|event| event.event_type == "discovered_client_adopt"
                && event.outcome == "success"
                && event
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("site=HQ") && detail.contains("building=West"))),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn discovered_adopt_rejects_invalid_site_and_building_tags() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let ca_pem = test_ca_pem();
        configure_loopback_adoption(&state, &ca_pem);
        record_sample(
            state.discovered_clients().as_ref(),
            "ripley-adopt-tags",
            "tag-display",
        );
        let repo = state.client_repository();
        let admin = session_for(&repo, "disc-admin-adopt-tags", "admin").await;
        let app = crate::api::router(state);

        let too_long = "x".repeat(65);
        let (status, body) = http_json_body(
            &app,
            "POST",
            "/api/clients/discovered/ripley-adopt-tags/adopt",
            Some(&admin),
            Some(&format!(
                r#"{{"pairing_code":"123456","site":"{too_long}"}}"#
            )),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");

        let (status, body) = http_json_body(
            &app,
            "POST",
            "/api/clients/discovered/ripley-adopt-tags/adopt",
            Some(&admin),
            Some("{\"pairing_code\":\"123456\",\"building\":\"West\\nWing\"}"),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");

        let events = repo.list_audit_events(20).await.unwrap();
        assert!(
            events.iter().any(|event| event.event_type == "discovered_client_adopt"
                && event.detail.as_deref() == Some("invalid_site")),
            "{events:?}"
        );
        assert!(
            events.iter().any(|event| event.event_type == "discovered_client_adopt"
                && event.detail.as_deref() == Some("invalid_building")),
            "{events:?}"
        );
    }

    struct AdoptionServersHook;

    impl crate::cluster_hooks::ClusterHooks for AdoptionServersHook {
        fn adoption_servers(
            &self,
            _client_id: &str,
            site: Option<&str>,
            building: Option<&str>,
            _servers: &[String],
        ) -> Option<Vec<String>> {
            if site == Some("HQ") && building == Some("West") {
                Some(vec![
                    "https://hq-primary.example:3000".into(),
                    "https://hq-standby.example:3000".into(),
                ])
            } else {
                None
            }
        }

        fn on_checkin_response(
            &self,
            client: &crate::cluster_hooks::CheckinClientContext,
            response: &mut serde_json::Value,
        ) {
            if client.site.as_deref() == Some("HQ") {
                response["servers"] =
                    serde_json::json!(["https://hq-primary.example:3000", "https://hq-standby.example:3000"]);
            }
        }
    }

    #[tokio::test]
    async fn discovered_adopt_uses_cluster_hook_servers_and_refreshes_on_checkin() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let state = crate::test_db::runtime_state()
            .await
            .with_cluster_hooks(std::sync::Arc::new(AdoptionServersHook));
        let ca_pem = test_ca_pem();
        configure_loopback_adoption(&state, &ca_pem);
        let client_id = format!("ripley-adopt-hook-{}", uuid::Uuid::new_v4().simple());
        let player = start_live_player(&client_id);
        record_live_player(state.discovered_clients().as_ref(), &player);
        let repo = state.client_repository();
        let admin = session_for(&repo, "disc-admin-adopt-hook", "admin").await;
        let app = crate::api::router(state.clone());
        let code = live_player_code(&player);
        let (status, body) = http_json_body(
            &app,
            "POST",
            &format!("/api/clients/discovered/{client_id}/adopt"),
            Some(&admin),
            Some(&format!(
                r#"{{"pairing_code":"{code}","site":"HQ","building":"West"}}"#
            )),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        let stored: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(player.install.join("servers.json")).unwrap(),
        )
        .unwrap();
        let servers = stored["servers"].as_array().expect("servers list");
        assert!(
            servers
                .iter()
                .any(|item| item.as_str() == Some("https://hq-primary.example:3000")),
            "{stored}"
        );
        assert!(
            servers
                .iter()
                .any(|item| item.as_str() == Some("https://hq-standby.example:3000")),
            "{stored}"
        );

        use axum::body::{to_bytes, Body};
        use tower::ServiceExt;
        let payload = serde_json::json!({
            "client_id": client_id,
            "hostname": "adopt-display",
            "address": "127.0.0.1",
            "client_agent": true,
            "client_auth_token": "t".repeat(32),
        });
        let response = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/clients/register")
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let registered: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(registered["site"], "HQ", "{registered}");
        assert_eq!(registered["building"], "West", "{registered}");
        assert_eq!(
            registered["servers"],
            serde_json::json!(["https://hq-primary.example:3000", "https://hq-standby.example:3000"]),
            "{registered}"
        );
    }
}
