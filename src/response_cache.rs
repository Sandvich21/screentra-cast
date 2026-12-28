//! In-memory ETag cache for player JSON responses.
//!
//! Entries are keyed by route plus client/display, layout id, or add-on
//! channel. Each entry stores the canonical serialized bytes, a strong ETag
//! (quoted SHA-256 of those bytes), and the build time. A short TTL and a
//! bounded capacity keep memory in check; write paths call the invalidation
//! helpers so Phase 3 LISTEN/NOTIFY can hook the same functions later.

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const DEFAULT_TTL: Duration = Duration::from_secs(5);
pub const DEFAULT_CAPACITY: usize = 2048;
pub const CONFIG_VOLATILE_FIELDS: &[&str] = &["server_time", "next_checkin_seconds"];

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CacheKey {
    ClientConfig {
        client_id: String,
    },
    DisplayConfig {
        client_id: String,
        display_index: i64,
    },
    LayoutPlayer {
        layout_id: String,
    },
    AddonChannel {
        addon_id: String,
        channel: String,
        public: bool,
        query: String,
    },
}

#[derive(Debug, Clone)]
pub struct CachedResponse {
    pub canonical_bytes: Vec<u8>,
    pub etag: String,
    pub built_at: Instant,
    pub client_id: Option<String>,
    pub layout_id: Option<String>,
    pub addon_id: Option<String>,
    /// Wall-clock instant after which this cached body must be rebuilt.
    pub next_change_at: Option<DateTime<Utc>>,
}

struct CacheInner {
    entries: HashMap<CacheKey, CachedResponse>,
    ttl: Duration,
    capacity: usize,
}

impl CacheInner {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            ttl: DEFAULT_TTL,
            capacity: DEFAULT_CAPACITY,
        }
    }

    fn expire_stale(&mut self, now: Instant) {
        let ttl = self.ttl;
        self.entries
            .retain(|_, entry| now.saturating_duration_since(entry.built_at) < ttl);
    }

    fn evict_if_needed(&mut self) {
        while self.entries.len() >= self.capacity {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.built_at)
                .map(|(key, _)| key.clone());
            if let Some(key) = oldest {
                self.entries.remove(&key);
            } else {
                break;
            }
        }
    }
}

fn cache() -> &'static Mutex<CacheInner> {
    static CACHE: OnceLock<Mutex<CacheInner>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(CacheInner::new()))
}

fn lock_cache() -> std::sync::MutexGuard<'static, CacheInner> {
    cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Strong ETag: quoted lowercase SHA-256 hex digest of `bytes`.
pub fn strong_etag(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    format!("\"{}\"", hex_encode(&digest))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Canonical config bytes used for the ETag: the payload without volatile fields.
pub fn canonical_config_bytes(payload: &serde_json::Value) -> Result<Vec<u8>, serde_json::Error> {
    let mut canonical = payload.clone();
    if let Some(object) = canonical.as_object_mut() {
        for field in CONFIG_VOLATILE_FIELDS {
            object.remove(*field);
        }
    }
    serde_json::to_vec(&canonical)
}

fn cache_deadline_from_bytes(bytes: &[u8]) -> Option<DateTime<Utc>> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let object = value.as_object()?;
    let now = Utc::now();
    let mut deadline: Option<DateTime<Utc>> = None;
    let mut consider = |parsed: DateTime<Utc>| {
        deadline = Some(match deadline {
            Some(current) if current <= parsed => current,
            _ => parsed,
        });
    };
    if let Some(raw) = object.get("next_change_at").and_then(|item| item.as_str()) {
        if let Ok(parsed) = crate::content_expiry::parse_timestamp_utc(raw) {
            consider(parsed);
        }
    }
    if let Some(raw) = object
        .get("emergency")
        .and_then(|item| item.get("expires_at"))
        .and_then(|item| item.as_str())
    {
        if let Ok(parsed) = crate::content_expiry::parse_timestamp_utc(raw) {
            if parsed > now {
                consider(parsed);
            }
        }
    }
    // Layout bodies carry publish/expiry windows. Only future bounds are
    // deadlines; a publish_at already in the past must not bust the cache.
    for field in ["expires_at", "publish_at"] {
        if let Some(raw) = object.get(field).and_then(|item| item.as_str()) {
            if let Ok(parsed) = crate::content_expiry::parse_timestamp_utc(raw) {
                if parsed > now {
                    consider(parsed);
                }
            }
        }
    }
    deadline
}

fn entry_is_past_deadline(entry: &CachedResponse, now: DateTime<Utc>) -> bool {
    entry.next_change_at.is_some_and(|deadline| now >= deadline)
}

pub fn lookup(key: &CacheKey) -> Option<CachedResponse> {
    let mut inner = lock_cache();
    let now = Instant::now();
    inner.expire_stale(now);
    let wall_now = Utc::now();
    if inner
        .entries
        .get(key)
        .is_some_and(|entry| entry_is_past_deadline(entry, wall_now))
    {
        inner.entries.remove(key);
        return None;
    }
    inner.entries.get(key).cloned()
}

pub fn store(key: CacheKey, entry: CachedResponse) {
    let mut inner = lock_cache();
    let now = Instant::now();
    inner.expire_stale(now);
    if !inner.entries.contains_key(&key) {
        inner.evict_if_needed();
    }
    inner.entries.insert(key, entry);
}

pub fn store_canonical(
    key: CacheKey,
    canonical_bytes: Vec<u8>,
    client_id: Option<String>,
    layout_id: Option<String>,
    addon_id: Option<String>,
) -> CachedResponse {
    let entry = CachedResponse {
        etag: strong_etag(&canonical_bytes),
        next_change_at: cache_deadline_from_bytes(&canonical_bytes),
        canonical_bytes,
        built_at: Instant::now(),
        client_id,
        layout_id,
        addon_id,
    };
    store(key, entry.clone());
    entry
}

pub fn invalidate_all() {
    lock_cache().entries.clear();
}

pub fn invalidate_client(client_id: &str) {
    lock_cache().entries.retain(|key, entry| {
        if entry.client_id.as_deref() == Some(client_id) {
            return false;
        }
        match key {
            CacheKey::ClientConfig { client_id: id }
            | CacheKey::DisplayConfig { client_id: id, .. } => id != client_id,
            _ => true,
        }
    });
}

pub fn invalidate_layout(layout_id: &str) {
    lock_cache().entries.retain(|key, entry| {
        if entry.layout_id.as_deref() == Some(layout_id) {
            return false;
        }
        match key {
            CacheKey::LayoutPlayer { layout_id: id } => id != layout_id,
            _ => true,
        }
    });
}

pub fn invalidate_addon(addon_id: &str) {
    lock_cache().entries.retain(|key, entry| {
        if entry.addon_id.as_deref() == Some(addon_id) {
            return false;
        }
        match key {
            CacheKey::AddonChannel { addon_id: id, .. } => id != addon_id,
            _ => true,
        }
    });
}

/// RFC 9110 If-None-Match: `*`, comma-separated lists, and weak `W/` prefixes.
pub fn if_none_match_matches(header_value: &str, etag: &str) -> bool {
    let current = normalize_etag(etag);
    if current.is_empty() {
        return false;
    }
    for raw in split_etags(header_value) {
        let candidate = raw.trim();
        if candidate == "*" {
            return true;
        }
        if normalize_etag(candidate) == current {
            return true;
        }
    }
    false
}

pub fn request_matches(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| if_none_match_matches(value, etag))
}

fn normalize_etag(value: &str) -> String {
    let trimmed = value.trim();
    let without_weak = trimmed
        .strip_prefix("W/")
        .or_else(|| trimmed.strip_prefix("w/"))
        .unwrap_or(trimmed)
        .trim();
    without_weak.to_string()
}

fn split_etags(header_value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_quotes = false;
    for (index, ch) in header_value.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                parts.push(&header_value[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&header_value[start..]);
    parts
}

pub fn not_modified(etag: &str) -> Response {
    let mut response = StatusCode::NOT_MODIFIED.into_response();
    insert_etag(response.headers_mut(), etag);
    response
}

pub fn json_bytes_response(bytes: Vec<u8>, etag: &str) -> Response {
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    insert_etag(response.headers_mut(), etag);
    response
}

pub fn json_bytes_response_with_cache_control(
    bytes: Vec<u8>,
    etag: &str,
    cache_control: &'static str,
) -> Response {
    let mut response = json_bytes_response(bytes, etag);
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    response
}

fn insert_etag(headers: &mut HeaderMap, etag: &str) {
    if let Ok(value) = HeaderValue::from_str(etag) {
        headers.insert(header::ETAG, value);
    }
}

/// Return 304 when If-None-Match matches; otherwise a 200 JSON body with ETag.
pub fn conditional_json_response(headers: &HeaderMap, bytes: Vec<u8>, etag: &str) -> Response {
    if request_matches(headers, etag) {
        not_modified(etag)
    } else {
        json_bytes_response(bytes, etag)
    }
}

pub fn conditional_json_response_with_cache_control(
    headers: &HeaderMap,
    bytes: Vec<u8>,
    etag: &str,
    cache_control: &'static str,
) -> Response {
    if request_matches(headers, etag) {
        let mut response = not_modified(etag);
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(cache_control),
        );
        response
    } else {
        json_bytes_response_with_cache_control(bytes, etag, cache_control)
    }
}

/// Rebuild a config 200 body from cached canonical bytes plus fresh volatile fields.
pub fn config_body_from_canonical(
    canonical_bytes: &[u8],
    server_time: &str,
    next_checkin_seconds: u64,
) -> Result<Vec<u8>, serde_json::Error> {
    let mut value: serde_json::Value = serde_json::from_slice(canonical_bytes)?;
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "server_time".to_string(),
            serde_json::Value::String(server_time.to_string()),
        );
        object.insert(
            "next_checkin_seconds".to_string(),
            serde_json::json!(next_checkin_seconds),
        );
    }
    serde_json::to_vec(&value)
}

#[cfg(test)]
pub static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub fn reset_for_test() {
    let mut inner = lock_cache();
    inner.entries.clear();
    inner.ttl = DEFAULT_TTL;
    inner.capacity = DEFAULT_CAPACITY;
}

#[cfg(test)]
pub fn set_ttl_for_test(ttl: Duration) {
    lock_cache().ttl = ttl;
}

#[cfg(test)]
pub fn set_capacity_for_test(capacity: usize) {
    lock_cache().capacity = capacity.max(1);
}

#[cfg(test)]
pub fn len_for_test() -> usize {
    lock_cache().entries.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::http::HeaderValue;

    fn test_guard() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn strong_etag_is_quoted_sha256_hex() {
        let etag = strong_etag(br#"{"ok":true}"#);
        assert!(etag.starts_with('"') && etag.ends_with('"'));
        let hex = &etag[1..etag.len() - 1];
        assert_eq!(hex.len(), 64);
        assert!(hex
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(etag, strong_etag(br#"{"ok":true}"#));
        assert_ne!(etag, strong_etag(br#"{"ok":false}"#));
    }

    #[test]
    fn canonical_config_bytes_drop_volatile_fields() {
        let payload = serde_json::json!({
            "client_id": "c1",
            "assigned_layout_id": "layout-1",
            "server_time": "2026-01-01T00:00:00Z",
            "next_checkin_seconds": 31,
            "sync_interval_seconds": 30
        });
        let first = canonical_config_bytes(&payload).unwrap();
        let mut later = payload.clone();
        later["server_time"] = serde_json::json!("2026-01-01T00:00:05Z");
        later["next_checkin_seconds"] = serde_json::json!(27);
        let second = canonical_config_bytes(&later).unwrap();
        assert_eq!(first, second);
        let parsed: serde_json::Value = serde_json::from_slice(&first).unwrap();
        assert!(parsed.get("server_time").is_none());
        assert!(parsed.get("next_checkin_seconds").is_none());
        assert_eq!(parsed["sync_interval_seconds"], 30);
    }

    #[test]
    fn if_none_match_accepts_lists_weak_prefix_and_star() {
        let etag = strong_etag(b"payload");
        assert!(if_none_match_matches(&etag, &etag));
        assert!(if_none_match_matches(&format!("W/{etag}"), &etag));
        assert!(if_none_match_matches("*", &etag));
        assert!(if_none_match_matches(
            &format!("\"other\", W/{etag}, \"third\""),
            &etag
        ));
        assert!(!if_none_match_matches("\"deadbeef\"", &etag));
        assert!(!if_none_match_matches("", &etag));
    }

    #[test]
    fn cache_does_not_serve_past_next_change_at() {
        let _guard = test_guard();
        reset_for_test();
        set_ttl_for_test(Duration::from_secs(30));
        let key = CacheKey::DisplayConfig {
            client_id: "client-expiry".into(),
            display_index: 0,
        };
        let past = (Utc::now() - chrono::Duration::seconds(2)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        store_canonical(
            key.clone(),
            format!(r#"{{"assigned_layout_id":"layout-a","next_change_at":"{past}"}}"#).into_bytes(),
            Some("client-expiry".into()),
            Some("layout-a".into()),
            None,
        );
        assert!(lookup(&key).is_none(), "cached config must expire at next_change_at");

        let future = (Utc::now() + chrono::Duration::hours(2)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        store_canonical(
            key.clone(),
            format!(r#"{{"assigned_layout_id":"layout-a","next_change_at":"{future}"}}"#).into_bytes(),
            Some("client-expiry".into()),
            Some("layout-a".into()),
            None,
        );
        assert!(lookup(&key).is_some(), "future next_change_at stays cached within TTL");
        reset_for_test();
    }

    #[test]
    fn cache_ttl_expiry_and_invalidation_helpers() {
        let _guard = test_guard();
        reset_for_test();
        set_ttl_for_test(Duration::from_millis(30));

        let client_key = CacheKey::DisplayConfig {
            client_id: "client-a".into(),
            display_index: 0,
        };
        store_canonical(
            client_key.clone(),
            br#"{"assigned_layout_id":"layout-a"}"#.to_vec(),
            Some("client-a".into()),
            Some("layout-a".into()),
            None,
        );
        store_canonical(
            CacheKey::LayoutPlayer {
                layout_id: "layout-a".into(),
            },
            br#"{"id":"layout-a"}"#.to_vec(),
            None,
            Some("layout-a".into()),
            None,
        );
        store_canonical(
            CacheKey::AddonChannel {
                addon_id: "screentra.weather".into(),
                channel: "forecast".into(),
                public: true,
                query: "lat=1".into(),
            },
            br#"{"payload":{}}"#.to_vec(),
            None,
            None,
            Some("screentra.weather".into()),
        );
        assert!(lookup(&client_key).is_some());

        invalidate_client("client-a");
        assert!(lookup(&client_key).is_none());
        assert!(lookup(&CacheKey::LayoutPlayer {
            layout_id: "layout-a".into()
        })
        .is_some());

        invalidate_layout("layout-a");
        assert!(lookup(&CacheKey::LayoutPlayer {
            layout_id: "layout-a".into()
        })
        .is_none());

        invalidate_addon("screentra.weather");
        assert_eq!(len_for_test(), 0);

        store_canonical(
            client_key.clone(),
            br#"{"assigned_layout_id":"layout-a"}"#.to_vec(),
            Some("client-a".into()),
            Some("layout-a".into()),
            None,
        );
        std::thread::sleep(Duration::from_millis(40));
        assert!(lookup(&client_key).is_none(), "expired entries must miss");

        reset_for_test();
        set_capacity_for_test(2);
        store_canonical(
            CacheKey::ClientConfig {
                client_id: "one".into(),
            },
            b"{}".to_vec(),
            Some("one".into()),
            None,
            None,
        );
        store_canonical(
            CacheKey::ClientConfig {
                client_id: "two".into(),
            },
            b"{}".to_vec(),
            Some("two".into()),
            None,
            None,
        );
        store_canonical(
            CacheKey::ClientConfig {
                client_id: "three".into(),
            },
            b"{}".to_vec(),
            Some("three".into()),
            None,
            None,
        );
        assert_eq!(len_for_test(), 2);
        invalidate_all();
        assert_eq!(len_for_test(), 0);
        reset_for_test();
    }

    #[tokio::test]
    async fn conditional_response_returns_304_with_etag_and_empty_body() {
        let bytes = br#"{"ok":true}"#.to_vec();
        let etag = strong_etag(&bytes);
        let mut headers = HeaderMap::new();
        headers.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_str(&format!("W/{etag}")).unwrap(),
        );
        let response = conditional_json_response(&headers, bytes.clone(), &etag);
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(response.headers()[header::ETAG], etag);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(body.is_empty());

        let fresh = conditional_json_response(&HeaderMap::new(), bytes.clone(), &etag);
        assert_eq!(fresh.status(), StatusCode::OK);
        assert_eq!(fresh.headers()[header::ETAG], etag);
        let body = to_bytes(fresh.into_body(), usize::MAX).await.unwrap();
        assert_eq!(&body[..], &bytes);
    }
}
