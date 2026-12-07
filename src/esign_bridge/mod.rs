//! E-sign bridge: send interactive layout entries to a separate Screentra E-sign
//! server over its signed bridge API instead of the built-in e-sign add-on.
//!
//! * Shipped as the first-party v2 package `screentra.esign-bridge` (seeded
//!   **disabled**). The code lives in the core; the package is the switch, the
//!   grant and the version pin. While it is not active nothing here runs.
//! * It is mutually exclusive with the built-in `screentra.esign` add-on: one
//!   cannot be turned on while the other is on, and if both somehow are, the
//!   bridge stays idle (built-in wins, nothing is sent twice).
//! * Pairing is one admin action: the e-sign URL, the CA to trust (for a private
//!   CA such as Caddy's internal root) and a one-time code. The admin confirms the
//!   CA fingerprint and the e-sign key fingerprint; both are pinned.
//! * Layouts stay on signage. Publishing checks the binding with e-sign and pins
//!   its `capture` in the layout revision; kiosk submissions are forwarded as
//!   signed entries. When e-sign is unreachable, entries that do not need a live
//!   identity check are kept in `layout_deliveries` (Postgres, retried with
//!   back-off); PIN / kiosk entries are refused with "signing unavailable" so a
//!   PIN is never stored at rest.

pub mod api;
pub mod client;
#[cfg(test)]
mod tests;

use crate::api::ClientRepository;
use crate::interactive_data::{q, x, DVal};
use client::{CallError, Http, PeerKey, Signer};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const ADDON_ID: &str = "screentra.esign-bridge";
/// Admin page id the System → Add-ons view maps to the bridge page.
pub const ADMIN_PAGE: &str = "esign-bridge";
const SETTINGS_KEY: &str = "esign_bridge";
const CALL_TIMEOUT: Duration = Duration::from_secs(12);
const CACHE_FOR: Duration = Duration::from_secs(2);

// ── Gate ─────────────────────────────────────────────────────────────────────

static ACTIVE_CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    static TEST_ACTIVE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static TEST_SECRETS: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Tests switch the package on for their own thread (off by default, like a fresh install).
#[cfg(test)]
pub fn force_active_for_test(value: Option<bool>) { TEST_ACTIVE.with(|c| c.set(value)); }
#[cfg(test)]
pub fn set_secrets_dir_for_test(dir: Option<PathBuf>) { TEST_SECRETS.with(|c| *c.borrow_mut() = dir); }

/// The `screentra.esign-bridge` package is installed, enabled, granted and not revoked.
pub fn addon_active() -> bool {
    #[cfg(test)]
    {
        return TEST_ACTIVE.with(|c| c.get()).unwrap_or(false);
    }
    #[allow(unreachable_code)]
    {
        if let Ok(guard) = ACTIVE_CACHE.lock() {
            if let Some((at, value)) = *guard {
                if at.elapsed() < CACHE_FOR { return value; }
            }
        }
        let value = read_active();
        if let Ok(mut guard) = ACTIVE_CACHE.lock() { *guard = Some((Instant::now(), value)); }
        value
    }
}

fn read_active() -> bool {
    match crate::addon_pkg_host::store().state(ADDON_ID) {
        Ok(Some(state)) => state.is_active(),
        Ok(None) => false,
        Err(error) => {
            log::warn!("e-sign bridge package state unreadable, treating as off: {error}");
            false
        }
    }
}

pub fn invalidate() {
    if let Ok(mut guard) = ACTIVE_CACHE.lock() { *guard = None; }
}

/// The bridge serves the "E-signature form" destination: its package is on and
/// the built-in add-on is off (if both are on, the built-in one keeps serving).
pub fn mode_active() -> bool { addon_active() && !crate::esign::gate::enabled() }

/// Which e-sign implementation the editor and the publish step use.
pub fn esign_mode() -> &'static str {
    if crate::esign::gate::enabled() { "builtin" } else if addon_active() { "bridge" } else { "off" }
}

// ── Config ───────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    pub url: String,
    #[serde(default)]
    pub ca_pem: Option<String>,
    #[serde(default)]
    pub ca_fingerprint: Option<String>,
    pub peer_id: String,
    pub label: String,
    pub server_public_key: String,
    pub server_key_fingerprint: String,
    pub key_file: String,
    pub peer_key_fingerprint: String,
    pub paired_at: String,
    #[serde(default)]
    pub paired_by: Option<String>,
    #[serde(default)]
    pub server_version: Option<String>,
}

impl Config {
    pub fn public_view(&self) -> Value {
        json!({
            "url": self.url, "ca_fingerprint": self.ca_fingerprint, "custom_ca": self.ca_pem.is_some(), "peer_id": self.peer_id, "label": self.label,
            "server_key_fingerprint": self.server_key_fingerprint, "peer_key_fingerprint": self.peer_key_fingerprint,
            "paired_at": self.paired_at, "paired_by": self.paired_by, "server_version": self.server_version,
            "plain_http": self.url.starts_with("http://"),
        })
    }
}

pub async fn load_config(repo: &ClientRepository) -> Result<Option<Config>, String> {
    let rows = q(repo, "SELECT value_json FROM destination_settings WHERE key = ?1", &[DVal::t(SETTINGS_KEY)]).await?;
    Ok(rows.first().and_then(|r| r[0].text()).and_then(|s| serde_json::from_str(&s).ok()))
}

async fn save_config(repo: &ClientRepository, c: &Config, by: Option<&str>) -> Result<(), String> {
    let json = serde_json::to_string(c).map_err(|e| e.to_string())?;
    x(repo, "INSERT INTO destination_settings (key, value_json, updated_at, updated_by) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (key) DO UPDATE SET value_json = EXCLUDED.value_json, updated_at = EXCLUDED.updated_at, updated_by = EXCLUDED.updated_by",
        &[DVal::t(SETTINGS_KEY), DVal::t(json), DVal::t(crate::interactive_data::now()), DVal::ot(by)]).await?;
    Ok(())
}

async fn delete_config(repo: &ClientRepository) -> Result<(), String> {
    x(repo, "DELETE FROM destination_settings WHERE key = ?1", &[DVal::t(SETTINGS_KEY)]).await.map(|_| ())
}

// ── Key storage (0600 file in the data dir; never in the database or a response) ──

fn secrets_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = TEST_SECRETS.with(|c| c.borrow().clone()) { return dir; }
    crate::addons::data_dir().join("addon-secrets").join(ADDON_ID)
}

fn valid_key_file(name: &str) -> bool {
    name.len() <= 64 && name.starts_with("peer-") && name.ends_with(".pk8") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

fn write_key(key: &PeerKey) -> Result<String, String> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let dir = secrets_dir();
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    let name = format!("peer-{}.pk8", &client::sha256_hex(key.public())[..16]);
    let path = dir.join(&name);
    let tmp = dir.join(format!(".{name}.{}", uuid::Uuid::new_v4().simple()));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).map_err(|e| format!("Cannot write the bridge key: {e}"))?;
    f.write_all(key.der()).and_then(|_| f.sync_all()).map_err(|e| format!("Cannot write the bridge key: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("Cannot store the bridge key: {e}"))?;
    Ok(name)
}

fn read_key(name: &str) -> Result<PeerKey, String> {
    if !valid_key_file(name) { return Err("The bridge key file name is invalid; pair again".into()); }
    let der = std::fs::read(secrets_dir().join(name)).map_err(|e| format!("The bridge key is missing ({e}); pair again"))?;
    PeerKey::from_der(&der)
}

fn remove_key(name: &str) {
    if valid_key_file(name) { let _ = std::fs::remove_file(secrets_dir().join(name)); }
}

// ── Health ───────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default, Serialize)]
pub struct Health {
    /// None: not checked yet.
    pub reachable: Option<bool>,
    pub last_check: Option<String>,
    pub last_ok: Option<String>,
    pub last_error: Option<String>,
    pub clock_skew_seconds: Option<i64>,
}

/// Per pairing (peer id), so a new pairing starts with a clean slate.
static HEALTH: Mutex<Option<std::collections::HashMap<String, Health>>> = Mutex::new(None);

pub fn health_of(peer_id: &str) -> Health {
    HEALTH.lock().ok().and_then(|h| h.as_ref().and_then(|m| m.get(peer_id).cloned())).unwrap_or_default()
}

pub async fn health(repo: &ClientRepository) -> Health {
    match load_config(repo).await.ok().flatten() { Some(c) => health_of(&c.peer_id), None => Health::default() }
}

fn with_health<T>(peer_id: &str, f: impl FnOnce(&mut Health) -> T) -> Option<T> {
    let mut guard = HEALTH.lock().ok()?;
    Some(f(guard.get_or_insert_with(Default::default).entry(peer_id.to_string()).or_default()))
}

/// Record the outcome of any call; returns true when it just came back.
fn note(peer_id: &str, ok: Result<(), String>) -> bool {
    let at = crate::interactive_data::now();
    with_health(peer_id, |h| {
    let was = h.reachable;
    h.last_check = Some(at.clone());
    match ok {
        Ok(()) => { h.reachable = Some(true); h.last_ok = Some(at); h.last_error = None; was != Some(true) }
        Err(e) => { h.reachable = Some(false); h.last_error = Some(e); false }
    }
    })
    .unwrap_or(false)
}

/// For kiosks: can an entry that needs e-sign right now be taken? (No details.)
pub async fn available(repo: &ClientRepository) -> bool {
    if !mode_active() { return false; }
    match load_config(repo).await.ok().flatten() { Some(c) => health_of(&c.peer_id).reachable != Some(false), None => false }
}

// ── Calls ────────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub enum BridgeError {
    /// The bridge is off or not paired.
    NotReady(String),
    /// Could not get a trustworthy answer (network, TLS, proxy error, bad signature, 5xx, 429).
    Unavailable(String),
    /// A real, signed e-sign answer refusing the request (4xx).
    Refused(u16, Value),
}

impl BridgeError {
    pub fn message(&self) -> String {
        match self {
            BridgeError::NotReady(m) | BridgeError::Unavailable(m) => m.clone(),
            BridgeError::Refused(_, v) => v["error"].as_str().unwrap_or("The e-sign server refused the request").to_string(),
        }
    }
}

struct Session { http: Http, key: PeerKey, server_public: Vec<u8>, config: Config }

async fn session(repo: &ClientRepository) -> Result<Session, BridgeError> {
    if !addon_active() { return Err(BridgeError::NotReady("The E-sign bridge add-on is off (System → Add-ons)".into())); }
    if crate::esign::gate::enabled() { return Err(BridgeError::NotReady("The built-in E-signatures add-on is on; turn it off to use the E-sign bridge".into())); }
    let config = load_config(repo).await.map_err(BridgeError::NotReady)?.ok_or_else(|| BridgeError::NotReady("The E-sign bridge is not paired with an e-sign server yet".into()))?;
    let key = read_key(&config.key_file).map_err(BridgeError::NotReady)?;
    let server_public = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &config.server_public_key).map_err(|_| BridgeError::NotReady("The pinned e-sign key is damaged; pair again".into()))?;
    let http = Http::new(&config.url, config.ca_pem.as_deref(), CALL_TIMEOUT).map_err(BridgeError::NotReady)?;
    Ok(Session { http, key, server_public, config })
}

/// One signed call; an unsigned 401 (e.g. "Nonce already used" after a lost answer) is tried once more with a new nonce.
async fn call(repo: &ClientRepository, method: reqwest::Method, path: &str, body: Option<(&[u8], &str)>) -> Result<(u16, Value), BridgeError> {
    let s = session(repo).await?;
    call_with(&s, method, path, body).await
}

async fn call_with(s: &Session, method: reqwest::Method, path: &str, body: Option<(&[u8], &str)>) -> Result<(u16, Value), BridgeError> {
    let signer = Signer { peer_id: &s.config.peer_id, key: &s.key, server_public: &s.server_public };
    let mut result = s.http.signed(&signer, method.clone(), path, body).await;
    if matches!(&result, Err(e) if e.is_auth_refusal()) {
        result = s.http.signed(&signer, method, path, body).await;
    }
    match result {
        Ok((status, v)) if status == 429 || status >= 500 => {
            let msg = format!("The e-sign server is busy or failing (HTTP {status}): {}", v["error"].as_str().unwrap_or(""));
            note(&s.config.peer_id, Err(msg.clone()));
            Err(BridgeError::Unavailable(msg))
        }
        Ok((status, v)) => {
            if note(&s.config.peer_id, Ok(())) { log::info!("e-sign bridge: {} is reachable again", s.config.url); }
            if status >= 400 { Err(BridgeError::Refused(status, v)) } else { Ok((status, v)) }
        }
        Err(e) => {
            let msg = e.message();
            note(&s.config.peer_id, Err(msg.clone()));
            Err(BridgeError::Unavailable(msg))
        }
    }
}

async fn get_json(repo: &ClientRepository, path: &str) -> Result<Value, BridgeError> {
    call(repo, reqwest::Method::GET, path, None).await.map(|(_, v)| v)
}

async fn post_json(repo: &ClientRepository, path: &str, body: &Value) -> Result<(u16, Value), BridgeError> {
    let raw = body.to_string();
    call(repo, reqwest::Method::POST, path, Some((raw.as_bytes(), "application/json"))).await
}

fn seg(id: &str) -> String { urlencoding::encode(id).into_owned() }

pub async fn ping(repo: &ClientRepository) -> Result<Value, BridgeError> {
    let v = get_json(repo, "/api/v1/ping").await?;
    if let (Some(t), Some(peer)) = (v["server_time"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()), v["peer_id"].as_str()) {
        let skew = t.timestamp() - chrono::Utc::now().timestamp();
        with_health(peer, |h| h.clock_skew_seconds = Some(skew));
    }
    Ok(v)
}

pub async fn templates(repo: &ClientRepository) -> Result<Value, BridgeError> { get_json(repo, "/api/v1/templates").await }
pub async fn template(repo: &ClientRepository, id: &str) -> Result<Value, BridgeError> { get_json(repo, &format!("/api/v1/templates/{}", seg(id))).await }
pub async fn draft(repo: &ClientRepository, id: &str) -> Result<Value, BridgeError> { get_json(repo, &format!("/api/v1/drafts/{}", seg(id))).await }
pub async fn document(repo: &ClientRepository, id: &str) -> Result<Value, BridgeError> { get_json(repo, &format!("/api/v1/documents/{}", seg(id))).await }
pub async fn kiosks(repo: &ClientRepository) -> Result<Value, BridgeError> { get_json(repo, "/api/v1/kiosks").await }

pub async fn verify_pdf(repo: &ClientRepository, pdf: &[u8]) -> Result<Value, BridgeError> {
    call(repo, reqwest::Method::POST, "/api/v1/verify", Some((pdf, "application/pdf"))).await.map(|(_, v)| v)
}

pub async fn starter_layout(repo: &ClientRepository, id: &str, binding: &Value, name: Option<&str>) -> Result<Value, BridgeError> {
    post_json(repo, &format!("/api/v1/templates/{}/starter-layout", seg(id)), &json!({"binding": binding, "name": name})).await.map(|(_, v)| v)
}

/// Tell e-sign which displays this server has (so kiosks can be linked to them).
pub async fn sync_displays(repo: &ClientRepository) -> Result<usize, BridgeError> {
    let rows = q(repo, "SELECT id, name FROM clients ORDER BY id LIMIT 5000", &[]).await.map_err(BridgeError::NotReady)?;
    let displays: Vec<Value> = rows.iter().filter(|r| valid_display_id(&r[0].s())).map(|r| json!({"id": r[0].s(), "name": r[1].s().chars().take(120).collect::<String>()})).collect();
    let raw = json!({"displays": displays}).to_string();
    call(repo, reqwest::Method::PUT, "/api/v1/displays", Some((raw.as_bytes(), "application/json"))).await?;
    Ok(displays.len())
}

fn valid_display_id(id: &str) -> bool { !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')) }

// ── Binding check (publish) ──────────────────────────────────────────────────

/// What publishing pins for an e-sign destination served by the bridge.
#[derive(Clone, Debug)]
pub struct BridgeForm {
    pub id: String,
    pub name: String,
    pub version: i64,
    pub fields: Vec<Value>,
    pub capture: Value,
    pub binding: crate::esign::layout::EsignBinding,
}

/// Ask e-sign to check a layout's binding: `(errors, warnings, form)`.
pub async fn check_binding(repo: &ClientRepository, binding: &crate::esign::layout::EsignBinding, widgets: &[(String, Option<String>)], has_submit: bool) -> (Vec<String>, Vec<String>, Option<BridgeForm>) {
    let body = json!({"binding": binding, "widgets": widgets.iter().map(|(label, field)| json!({"label": label, "field": field})).collect::<Vec<_>>(), "has_submit": has_submit});
    let unreachable = |m: String| (vec![format!("E-signature: cannot check the form with the e-sign server ({m}). Try again when it is reachable.")], vec![], None);
    let v = match post_json(repo, "/api/v1/bindings/check", &body).await {
        Ok((_, v)) => v,
        Err(BridgeError::Refused(_, v)) => return (vec![format!("E-signature: {}", v["error"].as_str().unwrap_or("the e-sign server refused this binding"))], vec![], None),
        Err(e) => return unreachable(e.message()),
    };
    let strings = |k: &str| -> Vec<String> { v[k].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_string)).collect()).unwrap_or_default() };
    let (errors, warnings) = (strings("errors"), strings("warnings"));
    let (Some(capture), Ok(b)) = (v.get("capture").filter(|c| c.is_object()).cloned(), serde_json::from_value::<crate::esign::layout::EsignBinding>(v["binding"].clone())) else {
        return (errors, warnings, None);
    };
    let fields = v["fields"].as_array().cloned().unwrap_or_default();
    let version = capture["schema_version"].as_i64().unwrap_or(0);
    let name = match templates(repo).await {
        Ok(list) => list["templates"].as_array().and_then(|a| a.iter().find(|t| t["id"] == json!(b.template_id)).and_then(|t| t["name"].as_str().map(str::to_string))),
        Err(_) => None,
    }
    .unwrap_or_else(|| b.template_id.clone());
    (errors, warnings, Some(BridgeForm { id: b.template_id.clone(), name, version, fields, capture, binding: b }))
}

/// Clean a binding on e-sign (template id from a slug, defaults, mode checks) before it is saved on signage.
pub async fn clean_binding(repo: &ClientRepository, binding: crate::esign::layout::EsignBinding) -> Result<crate::esign::layout::EsignBinding, String> {
    let body = json!({"binding": binding, "widgets": [], "has_submit": true});
    match post_json(repo, "/api/v1/bindings/check", &body).await {
        Ok((_, v)) => serde_json::from_value(v["binding"].clone()).map_err(|_| "The e-sign server returned an unexpected binding".to_string()),
        Err(BridgeError::Refused(_, v)) => Err(v["error"].as_str().unwrap_or("The e-sign server refused this binding").to_string()),
        Err(e) => Err(format!("Cannot reach the e-sign server to check the form ({}).", e.message())),
    }
}

// ── Entries ──────────────────────────────────────────────────────────────────

/// Does this binding identify the person live (PIN / kiosk session)? Such entries are never queued.
pub fn needs_live_esign(entry: &Value) -> bool {
    matches!(entry["esign"]["identity"].as_str().unwrap_or("pin"), "pin" | "kiosk")
}

fn entry_body(p: &crate::interactive_data::SubmitPayload, revision: i64, entry: &Value, address: Option<&str>) -> Value {
    json!({
        "entry": {"id": p.id, "client_id": p.client_id, "display_index": p.display_index, "layout_id": p.layout_id, "layout_revision": revision,
                  "values": p.values, "collected_at": p.collected_at},
        "capture": entry["bridge_capture"],
        "client_address": address,
    })
}

/// Forward one entry. `Ok((value, duplicate))`.
pub async fn send_entry(repo: &ClientRepository, p: &crate::interactive_data::SubmitPayload, revision: i64, entry: &Value, address: Option<&str>) -> Result<(Value, bool), BridgeError> {
    if !entry["bridge_capture"].is_object() { return Err(BridgeError::Refused(409, json!({"error": "This layout's e-sign destination is damaged; publish the layout again"}))); }
    let (status, mut v) = post_json(repo, "/api/v1/entries", &entry_body(p, revision, entry, address)).await?;
    if v.is_object() { v["bridge"] = json!(true); }
    Ok((v, status == 200))
}

pub async fn dry_run(repo: &ClientRepository, p: &crate::interactive_data::SubmitPayload, revision: i64, entry: &Value) -> Result<Value, BridgeError> {
    post_json(repo, "/api/v1/entries/dry-run", &entry_body(p, revision, entry, None)).await.map(|(_, v)| v)
}

// ── Pairing ──────────────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
pub struct ProbeRequest {
    pub url: String,
    #[serde(default)]
    pub ca_pem: Option<String>,
}

fn clean_pem(pem: &Option<String>) -> Option<String> { pem.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| format!("{s}\n")) }

/// Look at an e-sign server before pairing: TLS chain, CA and server key fingerprints.
pub async fn probe(req: &ProbeRequest) -> Result<Value, String> {
    let url = client::normalize_url(&req.url)?;
    let ca_pem = clean_pem(&req.ca_pem);
    let ca_fps: Vec<String> = match &ca_pem { Some(p) => client::parse_ca_pem(p)?.iter().map(|c| client::cert_fingerprint(c.as_ref())).collect(), None => vec![] };
    let https = url.starts_with("https://");
    let http = Http::new(&url, ca_pem.as_deref(), CALL_TIMEOUT)?;
    let (verified, tls_error, chain, discovery) = match http.plain(reqwest::Method::GET, "/api/v1", None).await {
        Ok((200, v)) => (https, None, http.presented_chain(), v),
        Ok((status, _)) => return Err(format!("{url}/api/v1 answered HTTP {status}; is this a Screentra E-sign server?")),
        Err(CallError::Transport { message, tls: true }) => {
            // Show what the server presents (nothing is trusted or sent but GET /api/v1).
            let inspect = Http::inspect(&url, CALL_TIMEOUT)?;
            let v = inspect.plain(reqwest::Method::GET, "/api/v1", None).await.map(|(_, v)| v).unwrap_or(Value::Null);
            (false, Some(message), inspect.presented_chain(), v)
        }
        Err(e) => return Err(e.message()),
    };
    if discovery["api"] != json!("screentra-esign-bridge") {
        return Err(format!("{url} does not look like a Screentra E-sign server (no bridge API at /api/v1)"));
    }
    if discovery["api_version"] != json!(1) {
        return Err(format!("The e-sign server speaks bridge API version {}, this signage server speaks 1", discovery["api_version"]));
    }
    let mut warnings = Vec::new();
    if !https { warnings.push("Plain HTTP: requests are signed, but entries (names, form values, PINs) travel unencrypted. Use HTTPS unless this is a trusted LAN segment.".to_string()); }
    if tls_error.is_some() && ca_pem.is_none() { warnings.push("The server's certificate is not from a public CA. Upload the e-sign CA certificate (for the Caddy quick-start: /opt/screentra-esign/deploy/caddy-root.crt on the e-sign host) and compare its fingerprint.".to_string()); }
    Ok(json!({
        "url": url, "https": https, "tls_verified": verified, "tls_error": tls_error, "presented_chain": chain, "ca_fingerprints": ca_fps,
        "server_version": discovery["server_version"], "api_version": discovery["api_version"],
        "server_key_fingerprint": discovery["server_key"]["fingerprint"], "warnings": warnings,
        "ready_to_pair": (verified || !https) && discovery["server_key"]["public_key"].is_string(),
    }))
}

#[derive(Debug, Default, Deserialize)]
pub struct PairRequest {
    pub url: String,
    #[serde(default)]
    pub ca_pem: Option<String>,
    pub code: String,
    #[serde(default)]
    pub label: Option<String>,
    /// The admin's confirmation: the fingerprints shown by `probe`, sent back unchanged.
    pub confirm_server_key_fingerprint: String,
    #[serde(default)]
    pub confirm_ca_fingerprint: Option<String>,
    #[serde(default)]
    pub allow_plain_http: bool,
}

pub async fn pair(repo: &ClientRepository, req: &PairRequest, by: Option<&str>) -> Result<Value, (u16, String)> {
    let bad = |m: String| (400u16, m);
    if !addon_active() { return Err((409, "Turn on the E-sign bridge add-on first (System → Add-ons)".into())); }
    if crate::esign::gate::enabled() { return Err((409, "The built-in E-signatures add-on is on. Turn it off before pairing the bridge (only one may serve the E-signature destination).".into())); }
    let url = client::normalize_url(&req.url).map_err(bad)?;
    if url.starts_with("http://") && !req.allow_plain_http { return Err(bad("Plain HTTP needs the explicit \"trusted LAN\" confirmation".into())); }
    let ca_pem = clean_pem(&req.ca_pem);
    let ca_fp = match &ca_pem {
        Some(p) => {
            let certs = client::parse_ca_pem(p).map_err(bad)?;
            let fp = client::cert_fingerprint(certs[0].as_ref());
            if req.confirm_ca_fingerprint.as_deref().map(|s| s.trim().to_ascii_uppercase()) != Some(fp.clone()) {
                return Err(bad("Confirm the CA certificate fingerprint first".into()));
            }
            Some(fp)
        }
        None => None,
    };
    let code = req.code.trim();
    if code.is_empty() || code.len() > 64 { return Err(bad("Enter the pairing code from the e-sign server (Signage bridge → Create pairing code)".into())); }
    let label = req.label.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(80).collect::<String>()).unwrap_or_else(|| "Screentra Cast signage".into());
    let http = Http::new(&url, ca_pem.as_deref(), CALL_TIMEOUT).map_err(bad)?;
    let (status, discovery) = http.plain(reqwest::Method::GET, "/api/v1", None).await.map_err(|e| (502u16, e.message()))?;
    if status != 200 || discovery["api"] != json!("screentra-esign-bridge") { return Err((502, "That address is not a Screentra E-sign server".into())); }
    let shown = discovery["server_key"]["fingerprint"].as_str().unwrap_or("").to_string();
    if shown.is_empty() || shown != req.confirm_server_key_fingerprint.trim() {
        return Err((409, format!("The e-sign key fingerprint is now {shown:?}, not the one you confirmed. Check the server and start again.")));
    }
    let key = PeerKey::generate().map_err(|e| (500u16, e))?;
    let (status, v) = http
        .plain(reqwest::Method::POST, "/api/v1/pair", Some(&json!({"code": code, "public_key": key.public_b64(), "label": label})))
        .await
        .map_err(|e| (502u16, e.message()))?;
    if status != 201 {
        return Err((if status == 409 { 409 } else { 400 }, v["error"].as_str().unwrap_or("Pairing was refused").to_string()));
    }
    let server_public_b64 = v["server_public_key"].as_str().unwrap_or("").to_string();
    let server_public = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &server_public_b64).map_err(|_| (502u16, "The e-sign server sent a bad key".to_string()))?;
    if server_public.len() != 32 || client::key_fingerprint(&server_public) != shown {
        return Err((502, "The key e-sign paired with does not match the fingerprint you confirmed; nothing was saved. Revoke the new peer on the e-sign server.".into()));
    }
    let peer_id = v["peer_id"].as_str().filter(|s| !s.is_empty() && s.len() <= 128).ok_or((502u16, "The e-sign server sent no peer id".to_string()))?.to_string();
    let key_file = write_key(&key).map_err(|e| (500u16, e))?;
    let old = load_config(repo).await.ok().flatten();
    let config = Config {
        url, ca_pem, ca_fingerprint: ca_fp, peer_id, label, server_public_key: server_public_b64, server_key_fingerprint: shown,
        key_file, peer_key_fingerprint: client::key_fingerprint(key.public()), paired_at: crate::interactive_data::now(), paired_by: by.map(str::to_string),
        server_version: discovery["server_version"].as_str().map(str::to_string),
    };
    save_config(repo, &config, by).await.map_err(|e| (500u16, e))?;
    if let Some(old) = old { if old.key_file != config.key_file { remove_key(&old.key_file); } }
    // Prove the whole chain once: a signed request and a verified signed answer.
    let ping = ping(repo).await;
    let displays = sync_displays(repo).await;
    Ok(json!({
        "paired": true, "config": config.public_view(),
        "ping": match &ping { Ok(v) => json!({"ok": true, "server_time": v["server_time"]}), Err(e) => json!({"ok": false, "error": e.message()}) },
        "displays": match displays { Ok(n) => json!({"ok": true, "count": n}), Err(e) => json!({"ok": false, "error": e.message()}) },
    }))
}

/// Forget the pairing on this side (the e-sign admin should revoke the peer too).
pub async fn unpair(repo: &ClientRepository) -> Result<(), String> {
    if let Some(c) = load_config(repo).await? { remove_key(&c.key_file); }
    delete_config(repo).await?;
    Ok(())
}

// ── Monitor ──────────────────────────────────────────────────────────────────

/// Bring every waiting bridge entry forward (after e-sign comes back) and send what is due.
pub async fn drain_now(repo: &ClientRepository) -> Result<usize, String> {
    x(repo, "UPDATE layout_deliveries SET next_attempt_at = NULL WHERE destination = 'esign' AND status = 'pending' AND payload_json LIKE '%\"bridge\":true%'", &[]).await?;
    crate::destinations::try_run_due(repo, 100).await
}

pub async fn queue_counts(repo: &ClientRepository) -> Value {
    let rows = q(repo, "SELECT status, COUNT(*) FROM layout_deliveries WHERE destination = 'esign' AND (payload_json LIKE '%\"bridge\":true%' OR result_json LIKE '%\"bridge\":true%') GROUP BY status", &[]).await.unwrap_or_default();
    let mut out = json!({"pending": 0, "delivered": 0, "failed": 0});
    for r in rows { out[r[0].s()] = json!(r[1].int().unwrap_or(0)); }
    out
}

/// Every 30 s while the bridge is on and paired: ping; on recovery, drain the queue; every 10 minutes, sync displays.
pub fn spawn_monitor(repo: ClientRepository) {
    tokio::spawn(async move {
        let mut last_sync: Option<Instant> = None;
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            if !mode_active() || load_config(&repo).await.ok().flatten().is_none() { continue; }
            let peer = load_config(&repo).await.ok().flatten().map(|c| c.peer_id).unwrap_or_default();
            let was = health_of(&peer).reachable;
            let ok = ping(&repo).await.is_ok();
            if ok {
                if was != Some(true) || queue_counts(&repo).await["pending"].as_i64().unwrap_or(0) > 0 {
                    match drain_now(&repo).await {
                        Ok(n) if n > 0 => log::info!("e-sign bridge: sent {n} waiting entr{}", if n == 1 { "y" } else { "ies" }),
                        Ok(_) => {}
                        Err(e) => log::warn!("e-sign bridge: could not drain the queue: {e}"),
                    }
                }
                if last_sync.is_none_or(|t| t.elapsed() > Duration::from_secs(600)) {
                    match sync_displays(&repo).await { Ok(_) => last_sync = Some(Instant::now()), Err(e) => log::warn!("e-sign bridge: display sync failed: {}", e.message()) }
                }
            } else if was != Some(false) {
                log::warn!("e-sign bridge: e-sign server unreachable: {}", health_of(&peer).last_error.unwrap_or_default());
            }
        }
    });
}
