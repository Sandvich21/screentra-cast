//! Where an interactive layout sends what people type at the kiosk.
//!
//! A layout has one or more destinations, always listed in the same order:
//! `data` (a built-in Data Table, no add-on), `esign` (an e-signature form on a
//! separate e-sign server, needs the E-sign bridge add-on) and `google` (a row
//! appended to a Google Sheet).
//!
//! With several destinations the server fans a submission out to each one on
//! its own. The client's UUID is the key everywhere, so a replay never makes a
//! second record, draft or sheet row. Every destination has its own row in
//! `layout_deliveries` (status, attempts, last error). Anything the person can
//! fix (a bad field, a wrong PIN) is refused before something is written;
//! after that, a destination that fails does not undo or repeat the others, it
//! is retried on its own with a back-off.

use crate::api::ClientRepository;
use crate::interactive_data::{
    audit_stmt, check_submitted, now, q, revision_snapshot, tx, version_fields, x, DVal, FieldError, OpError, Principal, SubmitOutcome, SubmitPayload,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension, Json,
};
use base64::{engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD}, Engine};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const ORDER: [&str; 3] = ["data", "esign", "google"];

/// Keep only known destinations, once each, in the fixed order.
pub fn order(list: &[String]) -> Vec<String> {
    ORDER.iter().filter(|d| list.iter().any(|x| x == *d)).map(|d| d.to_string()).collect()
}

fn ts() -> String { Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true) }
fn ts_in(seconds: i64) -> String { (Utc::now() + chrono::Duration::seconds(seconds)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true) }

// ── Google Sheets binding ────────────────────────────────────────────────────

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GoogleColumn {
    pub widget_id: String,
    #[serde(default)]
    pub header: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GoogleBinding {
    /// A spreadsheet link or id (stored as the id).
    #[serde(default)]
    pub spreadsheet: String,
    #[serde(default = "default_sheet")]
    pub sheet: String,
    #[serde(default)]
    pub columns: Vec<GoogleColumn>,
    /// Add "Received at", "Display" and "Record id" after the columns.
    #[serde(default = "yes")]
    pub include_meta: bool,
}

fn default_sheet() -> String { "Sheet1".into() }
fn yes() -> bool { true }

impl Default for GoogleBinding {
    fn default() -> Self { Self { spreadsheet: String::new(), sheet: default_sheet(), columns: vec![], include_meta: true } }
}

pub const META_HEADERS: [&str; 3] = ["Received at", "Display", "Record id"];

pub fn spreadsheet_id(input: &str) -> Result<String, String> {
    let t = input.trim();
    if t.is_empty() { return Ok(String::new()); }
    let candidate = match t.find("/spreadsheets/d/") {
        Some(i) => t[i + "/spreadsheets/d/".len()..].split(|c| c == '/' || c == '?' || c == '#').next().unwrap_or(""),
        None => t,
    };
    let ok = (20..=100).contains(&candidate.len()) && candidate.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok { Ok(candidate.to_string()) } else { Err("That is not a link to a Google Sheet (or its id)".into()) }
}

impl GoogleBinding {
    pub fn clean(mut self) -> Result<Self, String> {
        self.spreadsheet = spreadsheet_id(&self.spreadsheet)?;
        let sheet = self.sheet.trim().to_string();
        if sheet.is_empty() { self.sheet = default_sheet(); } else {
            if sheet.chars().count() > 100 || sheet.chars().any(|c| c.is_control() || "[]*?:/\\".contains(c)) {
                return Err("The sheet (tab) name is not valid".into());
            }
            self.sheet = sheet;
        }
        if self.columns.len() > 60 { return Err("A Google Sheet can take up to 60 columns".into()); }
        let mut seen: Vec<String> = Vec::new();
        let mut columns = Vec::new();
        for (i, c) in self.columns.into_iter().enumerate() {
            if c.widget_id.is_empty() || c.widget_id.len() > 128 || c.widget_id.chars().any(char::is_control) { return Err("A column points at an unknown widget".into()); }
            if seen.contains(&c.widget_id) { continue; }
            seen.push(c.widget_id.clone());
            let header: String = c.header.trim().chars().filter(|c| !c.is_control()).take(100).collect();
            columns.push(GoogleColumn { widget_id: c.widget_id, header: if header.is_empty() { format!("Column {}", i + 1) } else { header } });
        }
        self.columns = columns;
        Ok(self)
    }

    pub fn widget_keys(&self) -> Value {
        let mut m = Map::new();
        for c in &self.columns { m.insert(c.widget_id.clone(), json!(c.header)); }
        Value::Object(m)
    }
}

// ── Google connection (service account) ──────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct GoogleStatus {
    pub configured: bool,
    pub client_email: Option<String>,
    pub error: Option<String>,
}

struct ServiceAccount { client_email: String, private_key: String }

#[cfg(test)]
thread_local! { pub(crate) static TEST_SA_PATH: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) }; }

pub fn service_account_path() -> std::path::PathBuf {
    #[cfg(test)]
    if let Some(p) = TEST_SA_PATH.with(|c| c.borrow().clone()) { return p; }
    if let Ok(p) = std::env::var("SCREENTRA_GOOGLE_SA_PATH") {
        if !p.trim().is_empty() { return p.into(); }
    }
    legacy_service_account_path(std::env::var("SCREENTRA_ESIGN_KEY_PATH").ok(), std::env::var("SIGNAGE_DATA_DIR").ok())
}

/// Where the Google key has always been kept: next to the e-sign seal key of the removed built-in
/// add-on (`<data>/esign/google-service-account.json`, or beside `SCREENTRA_ESIGN_KEY_PATH` when that
/// was set). Kept unchanged so a server that already connected Google keeps working after 0.1.20.
fn legacy_service_account_path(esign_key_path: Option<String>, data_dir: Option<String>) -> std::path::PathBuf {
    if let Some(p) = esign_key_path.filter(|p| !p.trim().is_empty()) {
        return std::path::PathBuf::from(p).with_file_name("google-service-account.json");
    }
    std::path::Path::new(&data_dir.unwrap_or_else(|| "/home/board/data".into())).join("esign").join("google-service-account.json")
}

fn parse_service_account(text: &str) -> Result<ServiceAccount, String> {
    let v: Value = serde_json::from_str(text).map_err(|_| "That is not a valid JSON key file".to_string())?;
    if v.get("type").and_then(Value::as_str).map(|t| t != "service_account").unwrap_or(false) {
        return Err("This is not a service account key. In Google Cloud, create a key of type JSON for a service account.".into());
    }
    let client_email = v["client_email"].as_str().unwrap_or("").trim().to_string();
    let private_key = v["private_key"].as_str().unwrap_or("").to_string();
    if client_email.is_empty() || !client_email.contains('@') || private_key.is_empty() {
        return Err("The key file is missing client_email or private_key".into());
    }
    rsa_key(&private_key)?;
    Ok(ServiceAccount { client_email, private_key })
}

fn load_service_account() -> Result<ServiceAccount, String> {
    let text = std::fs::read_to_string(service_account_path()).map_err(|_| "Google is not connected yet".to_string())?;
    parse_service_account(&text)
}

pub async fn google_status(_repo: &ClientRepository) -> GoogleStatus {
    match load_service_account() {
        Ok(sa) => GoogleStatus { configured: true, client_email: Some(sa.client_email), error: None },
        Err(e) if e == "Google is not connected yet" => GoogleStatus { configured: false, client_email: None, error: None },
        Err(e) => GoogleStatus { configured: false, client_email: None, error: Some(e) },
    }
}

fn rsa_key(pem: &str) -> Result<ring::signature::RsaKeyPair, String> {
    let body: String = pem.lines().filter(|l| !l.trim_start().starts_with("-----")).map(str::trim).collect();
    let der = STANDARD.decode(body.as_bytes()).map_err(|_| "The private key in the file is not readable".to_string())?;
    ring::signature::RsaKeyPair::from_pkcs8(&der).map_err(|_| "The private key in the file is not a usable RSA key".to_string())
}

#[derive(Clone)]
struct Endpoints { token: String, sheets: String }

#[cfg(test)]
thread_local! { pub(crate) static TEST_ENDPOINTS: std::cell::RefCell<Option<(String, String)>> = const { std::cell::RefCell::new(None) }; }

fn endpoints() -> Endpoints {
    #[cfg(test)]
    if let Some((token, sheets)) = TEST_ENDPOINTS.with(|c| c.borrow().clone()) { return Endpoints { token, sheets }; }
    Endpoints { token: "https://oauth2.googleapis.com/token".into(), sheets: "https://sheets.googleapis.com".into() }
}

/// What went wrong: `Transient` (try again soon), `Config` (the admin has to
/// fix something, then it goes through) or `Permanent` (this entry will never fit).
#[derive(Debug, Clone, PartialEq)]
pub enum GKind { Transient, Config, Permanent }
#[derive(Debug, Clone)]
pub struct GErr { pub kind: GKind, pub message: String }
fn gerr(kind: GKind, message: impl Into<String>) -> GErr { GErr { kind, message: message.into() } }

fn http() -> &'static reqwest::Client {
    static C: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    C.get_or_init(|| reqwest::Client::builder().timeout(Duration::from_secs(10)).connect_timeout(Duration::from_secs(5)).build().unwrap_or_default())
}

static TOKEN: Mutex<Option<(String, String, Instant)>> = Mutex::new(None);

fn sign_jwt(sa: &ServiceAccount, audience: &str) -> Result<String, GErr> {
    let key = rsa_key(&sa.private_key).map_err(|e| gerr(GKind::Config, e))?;
    let iat = Utc::now().timestamp();
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = URL_SAFE_NO_PAD.encode(json!({"iss": sa.client_email, "scope": "https://www.googleapis.com/auth/spreadsheets", "aud": audience, "iat": iat, "exp": iat + 3600}).to_string().as_bytes());
    let input = format!("{header}.{claims}");
    let mut sig = vec![0u8; key.public().modulus_len()];
    key.sign(&ring::signature::RSA_PKCS1_SHA256, &ring::rand::SystemRandom::new(), input.as_bytes(), &mut sig).map_err(|_| gerr(GKind::Config, "Could not sign with the Google key"))?;
    Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig)))
}

async fn access_token(sa: &ServiceAccount) -> Result<String, GErr> {
    let ep = endpoints();
    if let Some((email, token, until)) = TOKEN.lock().ok().and_then(|g| g.clone()) {
        if email == format!("{}|{}", sa.client_email, ep.token) && until > Instant::now() { return Ok(token); }
    }
    let jwt = sign_jwt(sa, &ep.token)?;
    let body = format!("grant_type={}&assertion={}", urlencoding::encode("urn:ietf:params:oauth:grant-type:jwt-bearer"), urlencoding::encode(&jwt));
    let resp = http().post(&ep.token).header("content-type", "application/x-www-form-urlencoded").body(body).send().await.map_err(|e| gerr(GKind::Transient, format!("Could not reach Google: {}", e.without_url())))?;
    let status = resp.status();
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let why = v["error_description"].as_str().or_else(|| v["error"].as_str()).unwrap_or("no reason given");
        let kind = if status.as_u16() == 429 || status.is_server_error() { GKind::Transient } else { GKind::Config };
        return Err(gerr(kind, format!("Google refused the service account ({status}): {why}")));
    }
    let token = v["access_token"].as_str().ok_or_else(|| gerr(GKind::Transient, "Google sent no access token"))?.to_string();
    let ttl = v["expires_in"].as_u64().unwrap_or(3600).saturating_sub(120).max(30);
    if let Ok(mut g) = TOKEN.lock() { *g = Some((format!("{}|{}", sa.client_email, ep.token), token.clone(), Instant::now() + Duration::from_secs(ttl))); }
    Ok(token)
}

fn quote_sheet(sheet: &str) -> String { format!("'{}'", sheet.replace('\'', "''")) }

async fn sheets_error(resp: reqwest::Response, sa_email: &str) -> GErr {
    let status = resp.status();
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    let why = v["error"]["message"].as_str().unwrap_or("no reason given").to_string();
    match status.as_u16() {
        429 => gerr(GKind::Transient, format!("Google is busy (429): {why}")),
        s if s >= 500 => gerr(GKind::Transient, format!("Google had a problem ({s}): {why}")),
        401 => { if let Ok(mut g) = TOKEN.lock() { *g = None; } gerr(GKind::Transient, format!("Google did not accept the sign-in ({why})")) }
        403 => gerr(GKind::Config, format!("No access to the sheet. Share it with {sa_email} as an editor. ({why})")),
        404 => gerr(GKind::Config, format!("The sheet was not found. Check the link and that it is shared with {sa_email}. ({why})")),
        s => gerr(GKind::Permanent, format!("Google refused the row ({s}): {why}")),
    }
}

pub async fn google_append(spreadsheet: &str, sheet: &str, row: &[String]) -> Result<Value, GErr> {
    let sa = load_service_account().map_err(|e| gerr(GKind::Config, e))?;
    let token = access_token(&sa).await?;
    let url = format!("{}/v4/spreadsheets/{}/values/{}:append?valueInputOption=RAW&insertDataOption=INSERT_ROWS", endpoints().sheets, urlencoding::encode(spreadsheet), urlencoding::encode(&format!("{}!A1", quote_sheet(sheet))));
    let resp = http().post(url).bearer_auth(token).json(&json!({"majorDimension": "ROWS", "values": [row]})).send().await.map_err(|e| gerr(GKind::Transient, format!("Could not reach Google: {}", e.without_url())))?;
    if !resp.status().is_success() { return Err(sheets_error(resp, &sa.client_email).await); }
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    Ok(json!({"range": v["updates"]["updatedRange"]}))
}

/// Read-only check used by "Check connection" in the editor.
pub async fn google_check(spreadsheet: &str, sheet: &str) -> Result<Value, GErr> {
    let sa = load_service_account().map_err(|e| gerr(GKind::Config, e))?;
    let token = access_token(&sa).await?;
    let url = format!("{}/v4/spreadsheets/{}?fields=properties.title,sheets.properties.title", endpoints().sheets, urlencoding::encode(spreadsheet));
    let resp = http().get(url).bearer_auth(token).send().await.map_err(|e| gerr(GKind::Transient, format!("Could not reach Google: {}", e.without_url())))?;
    if !resp.status().is_success() { return Err(sheets_error(resp, &sa.client_email).await); }
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    let tabs: Vec<String> = v["sheets"].as_array().map(|a| a.iter().filter_map(|s| s["properties"]["title"].as_str().map(str::to_string)).collect()).unwrap_or_default();
    Ok(json!({"title": v["properties"]["title"], "tabs": tabs, "tab_found": tabs.iter().any(|t| t == sheet)}))
}

fn google_response(e: GErr) -> Response {
    let code = match e.kind { GKind::Transient => StatusCode::BAD_GATEWAY, _ => StatusCode::UNPROCESSABLE_ENTITY };
    (code, Json(json!({"error": e.message}))).into_response()
}

fn cell(v: Option<&Value>) -> String {
    let s = match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => if *b { "Yes".into() } else { "No".into() },
        Some(Value::Array(a)) => a.iter().map(|x| cell(Some(x))).collect::<Vec<_>>().join(", "),
        Some(other) => other.to_string(),
    };
    s.chars().filter(|c| !c.is_control() || *c == '\n').take(5000).collect()
}

fn google_row(entry: &Value, wv: &Map<String, Value>, p: &SubmitPayload) -> Vec<String> {
    let mut row: Vec<String> = entry["columns"].as_array().map(|cols| cols.iter().map(|c| cell(c["widget_id"].as_str().and_then(|id| wv.get(id)))).collect()).unwrap_or_default();
    if entry["include_meta"].as_bool().unwrap_or(true) {
        row.push(p.collected_at.clone().unwrap_or_else(now));
        row.push(p.client_id.clone());
        row.push(p.id.clone());
    }
    row
}

// ── Values per destination ───────────────────────────────────────────────────

/// Each widget's value by widget id. Players of layouts with several
/// destinations send `widget_values`; for the rest it is rebuilt from the
/// primary destination's keys.
fn widget_values(p: &SubmitPayload, capture: &Value) -> Map<String, Value> {
    if !p.widget_values.is_empty() { return p.widget_values.clone(); }
    let mut out = Map::new();
    if let Some(keys) = capture.get("widget_keys").and_then(Value::as_object) {
        for (wid, key) in keys {
            if let Some(v) = key.as_str().and_then(|k| p.values.get(k)) { out.insert(wid.clone(), v.clone()); }
        }
    }
    out
}

fn dest_values(wv: &Map<String, Value>, entry: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(keys) = entry.get("widget_keys").and_then(Value::as_object) {
        for (wid, key) in keys {
            if let (Some(k), Some(v)) = (key.as_str(), wv.get(wid)) { out.insert(k.to_string(), v.clone()); }
        }
    }
    out
}

fn widget_for_key(entry: &Value, key: &str) -> Option<String> {
    entry.get("widget_keys").and_then(Value::as_object).and_then(|m| m.iter().find(|(_, v)| v.as_str() == Some(key)).map(|(w, _)| w.clone()))
}

fn dest_label(id: &str) -> &'static str {
    match id { "data" => "Data collection", "esign" => "E-signature form", "google" => "Google Sheet", _ => "Destination" }
}

fn entry_id(entry: &Value) -> String {
    match entry.get("id").and_then(Value::as_str) {
        Some(i) => i.to_string(),
        None => if entry.get("kind").and_then(Value::as_str) == Some("esign") { "esign".into() } else { "data".into() },
    }
}

fn entries_of(capture: &Value) -> Vec<Value> {
    match capture.get("destinations").and_then(Value::as_array) {
        Some(list) => list.clone(),
        None => { let mut e = capture.clone(); let id = entry_id(&e); e["id"] = json!(id); vec![e] }
    }
}

async fn body_json(resp: Response) -> (StatusCode, Value) {
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap_or_default();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn describe_failure(v: &Value) -> String {
    let mut msg = v["error"].as_str().unwrap_or("The destination refused the entry").to_string();
    if let Some(errors) = v["errors"].as_array() {
        let more: Vec<String> = errors.iter().filter_map(|e| e["message"].as_str().map(|m| format!("{}: {}", e["label"].as_str().unwrap_or(""), m))).take(3).collect();
        if !more.is_empty() { msg = format!("{msg} ({})", more.join("; ")); }
    }
    msg.chars().take(500).collect()
}

/// Errors from a destination come back keyed by its own field keys; the
/// player shows them by widget.
async fn remap_response(resp: Response, entry: &Value) -> Response {
    if resp.status() != StatusCode::UNPROCESSABLE_ENTITY && resp.status() != StatusCode::CONFLICT { return resp; }
    let (status, mut v) = body_json(resp).await;
    if let Some(errors) = v.get_mut("errors").and_then(Value::as_array_mut) {
        for e in errors.iter_mut() {
            if let Some(w) = e["key"].as_str().and_then(|k| widget_for_key(entry, k)) { e["key"] = json!(format!("w:{w}")); }
        }
    }
    (status, Json(v)).into_response()
}

// ── Delivery rows ────────────────────────────────────────────────────────────

const DELIVERY_COLS: &str = "id, record_id, layout_id, layout_revision, destination, status, attempts, last_error, payload_json, created_at";

#[derive(Clone, Debug)]
struct Delivery { record_id: String, layout_id: String, revision: i64, destination: String, attempts: i64, payload: String, created_at: String }

fn delivery_from(r: &[DVal]) -> Delivery {
    Delivery { record_id: r[1].s(), layout_id: r[2].s(), revision: r[3].int().unwrap_or(0), destination: r[4].s(), attempts: r[6].int().unwrap_or(0), payload: r[8].s(), created_at: r[9].s() }
}

/// What gets stored so a destination can be tried again later.
#[derive(Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    payload: Option<SubmitPayload>,
    #[serde(default)]
    verified: bool,
    #[serde(default)]
    address: Option<String>,
    #[serde(default)]
    row: Vec<String>,
    /// Kept for the e-sign bridge (sent to a separate e-sign server).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    bridge: bool,
}

async fn insert_row(repo: &ClientRepository, p: &SubmitPayload, revision: i64, dest: &str, status: &str, payload: &str, next: Option<&str>) -> Result<bool, String> {
    let at = ts();
    x(repo,
        "INSERT INTO layout_deliveries (id, record_id, layout_id, layout_revision, destination, status, attempts, last_error, result_json, payload_json, next_attempt_at, created_at, updated_at, delivered_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, NULL, NULL, ?7, ?8, ?9, ?9, NULL) ON CONFLICT (record_id, destination) DO NOTHING",
        &[DVal::t(uuid::Uuid::new_v4().to_string()), DVal::t(&p.id), DVal::t(&p.layout_id), DVal::i(revision), DVal::t(dest), DVal::t(status), DVal::t(payload), DVal::ot(next), DVal::t(&at)],
    ).await.map(|n| n == 1)
}

async fn mark_delivered(repo: &ClientRepository, record: &str, dest: &str, result: &Value) {
    let at = ts();
    let _ = x(repo, "UPDATE layout_deliveries SET status = 'delivered', attempts = attempts + 1, last_error = NULL, result_json = ?3, payload_json = '{}', next_attempt_at = NULL, updated_at = ?4, delivered_at = ?4 WHERE record_id = ?1 AND destination = ?2",
        &[DVal::t(record), DVal::t(dest), DVal::t(result.to_string()), DVal::t(&at)]).await;
}

async fn mark_retry(repo: &ClientRepository, record: &str, dest: &str, error: &str, next: &str, count: bool) {
    let _ = x(repo, "UPDATE layout_deliveries SET status = 'pending', attempts = attempts + ?3, last_error = ?4, next_attempt_at = ?5, updated_at = ?6 WHERE record_id = ?1 AND destination = ?2 AND status <> 'delivered'",
        &[DVal::t(record), DVal::t(dest), DVal::i(count as i64), DVal::t(error), DVal::t(next), DVal::t(ts())]).await;
}

async fn mark_failed(repo: &ClientRepository, record: &str, dest: &str, error: &str) {
    let _ = x(repo, "UPDATE layout_deliveries SET status = 'failed', attempts = attempts + 1, last_error = ?3, next_attempt_at = NULL, updated_at = ?4 WHERE record_id = ?1 AND destination = ?2 AND status <> 'delivered'",
        &[DVal::t(record), DVal::t(dest), DVal::t(error), DVal::t(ts())]).await;
}

/// Take the right to try a row now (so a request and the worker never both send it).
async fn claim(repo: &ClientRepository, record: &str, dest: &str) -> bool {
    let now_s = ts();
    x(repo, "UPDATE layout_deliveries SET next_attempt_at = ?3, updated_at = ?4 WHERE record_id = ?1 AND destination = ?2 AND status = 'pending' AND (next_attempt_at IS NULL OR next_attempt_at <= ?4)",
        &[DVal::t(record), DVal::t(dest), DVal::t(ts_in(120)), DVal::t(&now_s)]).await.map(|n| n == 1).unwrap_or(false)
}

fn backoff(attempts: i64) -> i64 {
    const STEPS: [i64; 8] = [60, 300, 900, 3600, 10_800, 21_600, 43_200, 43_200];
    STEPS[(attempts.max(1) as usize - 1).min(STEPS.len() - 1)]
}

/// The e-sign bridge retries sooner (an outage of the e-sign server is usually a restart), and the
/// bridge monitor brings everything forward as soon as e-sign answers again.
fn bridge_backoff(attempts: i64) -> i64 {
    const STEPS: [i64; 8] = [20, 60, 180, 600, 1800, 3600, 10_800, 21_600];
    STEPS[(attempts.max(1) as usize - 1).min(STEPS.len() - 1)]
}

fn is_bridge(entry: &Value) -> bool { entry["via"] == json!("bridge") }
const MAX_ATTEMPTS: i64 = 14;

enum Attempt { Done(Value), Retry(String, bool), Failed(String) }

async fn attempt_google(repo: &ClientRepository, d: &Delivery, entry: &Value, st: &Stored) -> Attempt {
    let _ = repo;
    let (Some(sheet_id), sheet) = (entry["spreadsheet"].as_str(), entry["sheet"].as_str().unwrap_or("Sheet1")) else { return Attempt::Failed("The Google destination is damaged; publish the layout again".into()) };
    match google_append(sheet_id, sheet, &st.row).await {
        Ok(v) => Attempt::Done(v),
        Err(e) => match e.kind {
            GKind::Transient => Attempt::Retry(e.message, true),
            GKind::Config => {
                let old = chrono::DateTime::parse_from_rfc3339(&d.created_at).map(|t| Utc::now() - t.with_timezone(&Utc) > chrono::Duration::days(7)).unwrap_or(false);
                if old { Attempt::Failed(e.message) } else { Attempt::Retry(e.message, false) }
            }
            GKind::Permanent => Attempt::Failed(e.message),
        },
    }
}

async fn attempt_sync(repo: &ClientRepository, entry: &Value, st: &Stored, revision: i64) -> Attempt {
    let Some(p) = st.payload.clone() else { return Attempt::Failed("Nothing was kept to retry with. Submit the entry again at the display.".into()) };
    match crate::interactive_data::submit_to_capture(repo, p, st.verified, st.address.as_deref(), revision, entry).await {
        Ok(SubmitOutcome::Saved(v)) | Ok(SubmitOutcome::Duplicate(v)) => Attempt::Done(v),
        Err(resp) => {
            let (status, v) = body_json(resp).await;
            let msg = describe_failure(&v);
            if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS { Attempt::Retry(msg, true) } else { Attempt::Failed(msg) }
        }
    }
}

/// Try a claimed row from the stored payload and write the outcome.
async fn run_row(repo: &ClientRepository, d: &Delivery) -> &'static str {
    let snapshot = revision_snapshot(repo, &d.layout_id, Some(d.revision)).await.ok().flatten();
    let entry = snapshot.as_ref().and_then(|(_, s)| s.get("data_capture")).map(entries_of).and_then(|list| list.into_iter().find(|e| entry_id(e) == d.destination));
    let Some(entry) = entry else {
        mark_failed(repo, &d.record_id, &d.destination, "This destination is no longer part of the published layout").await;
        return "failed";
    };
    let Ok(st) = serde_json::from_str::<Stored>(&d.payload) else {
        mark_failed(repo, &d.record_id, &d.destination, "The kept entry could not be read").await;
        return "failed";
    };
    let bridge = is_bridge(&entry);
    let outcome = if d.destination == "google" { attempt_google(repo, d, &entry, &st).await } else if bridge { attempt_bridge(repo, &entry, &st, d.revision).await } else { attempt_sync(repo, &entry, &st, d.revision).await };
    settle(repo, d, outcome, bridge).await
}

async fn attempt_bridge(repo: &ClientRepository, entry: &Value, st: &Stored, revision: i64) -> Attempt {
    use crate::esign_bridge::BridgeError;
    let Some(p) = st.payload.as_ref() else { return Attempt::Failed("Nothing was kept to retry with. Submit the entry again at the display.".into()) };
    match crate::esign_bridge::send_entry(repo, p, revision, entry, st.address.as_deref()).await {
        Ok((v, _)) => Attempt::Done(v),
        Err(BridgeError::Unavailable(m)) => Attempt::Retry(m, true),
        // Turned off or not paired: wait (not counted) until an admin fixes it.
        Err(BridgeError::NotReady(m)) => Attempt::Retry(m, false),
        Err(BridgeError::Refused(_, v)) => Attempt::Failed(describe_failure(&v)),
    }
}

async fn settle(repo: &ClientRepository, d: &Delivery, outcome: Attempt, bridge: bool) -> &'static str {
    match outcome {
        Attempt::Done(v) => { mark_delivered(repo, &d.record_id, &d.destination, &v).await; "delivered" }
        Attempt::Retry(msg, counts) => {
            let attempts = d.attempts + counts as i64;
            if attempts >= MAX_ATTEMPTS {
                mark_failed(repo, &d.record_id, &d.destination, &msg).await;
                "failed"
            } else {
                let wait = match (counts, bridge) { (true, true) => bridge_backoff(attempts.max(1)), (true, false) => backoff(attempts.max(1)), (false, true) => 120, (false, false) => 600 };
                mark_retry(repo, &d.record_id, &d.destination, &msg, &ts_in(wait), counts).await;
                "queued"
            }
        }
        Attempt::Failed(msg) => { mark_failed(repo, &d.record_id, &d.destination, &msg).await; "failed" }
    }
}

#[cfg(test)]
pub async fn run_due(repo: &ClientRepository, limit: i64) -> usize {
    match try_run_due(repo, limit).await {
        Ok(ran) => ran,
        Err(error) => {
            log::warn!("destination worker: could not read due deliveries: {error}");
            0
        }
    }
}

/// One pass over the queue at a time in this process. `claim` leases a row by moving `next_attempt_at`
/// forward; the e-sign bridge's "send waiting entries now" resets `next_attempt_at`, which would also
/// release a lease the worker holds right now and send that entry twice. Both take this lock.
static RUN_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Like `run_due`, but a database error reading the due rows is returned instead of looking like "nothing due".
pub async fn try_run_due(repo: &ClientRepository, limit: i64) -> Result<usize, String> {
    let _pass = RUN_LOCK.lock().await;
    run_due_locked(repo, limit).await
}

/// Bring every waiting e-sign bridge entry forward and send it now (the bridge monitor on recovery, and the
/// admin's "send waiting entries now"). Never while another pass holds a lease.
pub(crate) async fn drain_bridge_now(repo: &ClientRepository, limit: i64) -> Result<usize, String> {
    let _pass = RUN_LOCK.lock().await;
    x(repo, "UPDATE layout_deliveries SET next_attempt_at = NULL WHERE destination = 'esign' AND status = 'pending' AND payload_json LIKE '%\"bridge\":true%'", &[]).await?;
    run_due_locked(repo, limit).await
}

async fn run_due_locked(repo: &ClientRepository, limit: i64) -> Result<usize, String> {
    let rows = q(repo, &format!("SELECT {DELIVERY_COLS} FROM layout_deliveries WHERE status = 'pending' AND (next_attempt_at IS NULL OR next_attempt_at <= ?1) ORDER BY created_at LIMIT ?2"), &[DVal::t(ts()), DVal::i(limit)]).await?;
    let mut ran = 0;
    for r in rows {
        let d = delivery_from(&r);
        if !claim(repo, &d.record_id, &d.destination).await { continue; }
        run_row(repo, &d).await;
        ran += 1;
    }
    Ok(ran)
}

/// Seconds the worker waits before its next pass: 30 normally, doubling after consecutive database errors (5 min cap).
pub(crate) fn worker_delay_secs(consecutive_errors: u32) -> u64 {
    (30u64 << consecutive_errors.min(4)).min(300)
}

pub fn spawn_worker(repo: ClientRepository) {
    tokio::spawn(async move {
        let mut errors = 0u32;
        loop {
            tokio::time::sleep(Duration::from_secs(worker_delay_secs(errors))).await;
            if crate::maintenance::writes_paused() {
                continue;
            }
            let Some(result) = crate::advisory_lock::try_with_job_lock_for_repo(
                &repo,
                crate::advisory_lock::JOB_DESTINATION_WORKER,
                || try_run_due(&repo, 25),
            )
            .await
            else {
                continue;
            };
            match result {
                Ok(_) => errors = 0,
                Err(error) => {
                    errors = errors.saturating_add(1);
                    log::warn!("destination worker: could not read due deliveries ({errors} in a row; next try in {}s): {error}", worker_delay_secs(errors));
                }
            }
        }
    });
}

// ── Fan-out ──────────────────────────────────────────────────────────────────

struct Plan { id: String, kind: String, entry: Value, payload: SubmitPayload, row: Vec<String> }

fn strip_secrets(p: &SubmitPayload) -> SubmitPayload {
    let mut q = p.clone();
    q.values.remove("$pin");
    q
}

pub(crate) async fn submit(repo: &ClientRepository, p: SubmitPayload, verified: bool, address: Option<&str>, revision: i64, capture: &Value) -> Result<SubmitOutcome, Response> {
    let internal = |e: String| OpError::Internal(e).into_response();
    let wv = widget_values(&p, capture);
    let mut plans: Vec<Plan> = Vec::new();
    for entry in entries_of(capture) {
        let id = entry_id(&entry);
        let kind = entry["kind"].as_str().unwrap_or("table").to_string();
        let mut payload = p.clone();
        payload.values = dest_values(&wv, &entry);
        payload.widget_values = Map::new();
        let row = if kind == "google" { google_row(&entry, &wv, &p) } else { vec![] };
        plans.push(Plan { id, kind, entry, payload, row });
    }
    // 1. What the person can fix is refused before anything is written.
    let mut errors: Vec<FieldError> = Vec::new();
    for plan in plans.iter().filter(|pl| pl.kind == "table") {
        if plan.entry.get("row_update").and_then(|v| v.get("mode")).and_then(Value::as_str) == Some("update") {
            continue;
        }
        let table_id = plan.entry["table_id"].as_str().unwrap_or("");
        let version = plan.entry["schema_version"].as_i64().unwrap_or(0);
        let fields = version_fields(repo, table_id, version).await.map_err(internal)?.unwrap_or_default();
        if let Err(list) = check_submitted(repo, &fields, &plan.payload.values).await {
            for mut e in list {
                if let Some(w) = widget_for_key(&plan.entry, &e.key) { e.key = format!("w:{w}"); }
                errors.push(e);
            }
        }
    }
    if !errors.is_empty() {
        return Err((StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": "Please check the highlighted fields", "errors": errors}))).into_response());
    }
    // 2. The e-sign form checks who is typing, so it goes first; then the table; then Google.
    let rank = |k: &str| match k { "esign" => 0, "table" => 1, _ => 2 };
    plans.sort_by_key(|pl| rank(&pl.kind));
    let mut any_ok = false;
    let mut all_duplicate = true;
    let mut merged = Map::new();
    let mut deliveries: Vec<Value> = Vec::new();
    for plan in &plans {
        if plan.kind == "google" {
            let stored = Stored { payload: None, verified, address: None, row: plan.row.clone(), bridge: false };
            let fresh = insert_row(repo, &p, revision, &plan.id, "pending", &serde_json::to_string(&stored).unwrap_or_default(), None).await.unwrap_or(true);
            let status = if claim(repo, &p.id, "google").await {
                let d = Delivery { record_id: p.id.clone(), layout_id: p.layout_id.clone(), revision, destination: "google".into(), attempts: 0, payload: serde_json::to_string(&stored).unwrap_or_default(), created_at: ts() };
                // The row may already have been tried (a replay): use its own attempt count.
                let attempts = q(repo, "SELECT attempts FROM layout_deliveries WHERE record_id = ?1 AND destination = 'google'", &[DVal::t(&p.id)]).await.ok().and_then(|r| r.first().and_then(|r| r[0].int())).unwrap_or(0);
                run_row(repo, &Delivery { attempts, ..d }).await.to_string()
            } else {
                current_status(repo, &p.id, "google").await
            };
            if fresh { all_duplicate = false; }
            any_ok = true;
            deliveries.push(json!({"destination": "google", "label": dest_label("google"), "status": status}));
            continue;
        }
        let bridge = is_bridge(&plan.entry);
        let stored = Stored { payload: Some(if plan.kind == "esign" { strip_secrets(&plan.payload) } else { plan.payload.clone() }), verified, address: address.map(str::to_string), row: vec![], bridge };
        let result = crate::interactive_data::submit_to_capture(repo, plan.payload.clone(), verified, address, revision, &plan.entry).await;
        match result {
            Ok(outcome) => {
                let (v, dup) = match outcome { SubmitOutcome::Saved(v) => (v, false), SubmitOutcome::Duplicate(v) => (v, true) };
                if bridge && v["queued"] == json!(true) {
                    // E-sign is unreachable: bridge_submit kept the entry; the other destinations go on.
                    all_duplicate = false;
                    any_ok = true;
                    deliveries.push(json!({"destination": plan.id, "label": dest_label(&plan.id), "status": "queued", "error": v["queue_reason"]}));
                    continue;
                }
                if !bridge {
                    // (bridge_submit records its own delivery row with e-sign's answer.)
                    let _ = insert_row(repo, &p, revision, &plan.id, "pending", "{}", Some(&ts_in(60))).await;
                    mark_delivered(repo, &p.id, &plan.id, &v).await;
                }
                if !dup { all_duplicate = false; }
                any_ok = true;
                if plan.kind == "esign" { for (k, val) in v.as_object().into_iter().flatten() { if k != "status" { merged.insert(k.clone(), val.clone()); } } }
                deliveries.push(json!({"destination": plan.id, "label": dest_label(&plan.id), "status": "delivered"}));
            }
            Err(resp) => {
                if !any_ok {
                    // Nothing has been accepted yet: the person (or the player's spool) hears about it, nothing was written.
                    return Err(remap_response(resp, &plan.entry).await);
                }
                let (status, v) = body_json(resp).await;
                let msg = describe_failure(&v);
                let transient = status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS;
                let wait = if bridge { bridge_backoff(1) } else { backoff(1) };
                let _ = insert_row(repo, &p, revision, &plan.id, if transient { "pending" } else { "failed" }, &serde_json::to_string(&stored).unwrap_or_default(), Some(&ts_in(wait))).await;
                if transient { mark_retry(repo, &p.id, &plan.id, &msg, &ts_in(wait), true).await; } else { mark_failed(repo, &p.id, &plan.id, &msg).await; }
                all_duplicate = false;
                deliveries.push(json!({"destination": plan.id, "label": dest_label(&plan.id), "status": if transient { "queued" } else { "failed" }, "error": msg}));
            }
        }
    }
    deliveries.sort_by_key(|d| ORDER.iter().position(|o| Some(*o) == d["destination"].as_str()).unwrap_or(9));
    let mut out = json!({"status": "saved", "id": p.id, "table_id": capture["table_id"], "schema_version": capture["schema_version"], "layout_revision": revision});
    for (k, v) in merged { if k != "table_id" && k != "schema_version" { out[k] = v; } }
    out["deliveries"] = Value::Array(deliveries);
    if all_duplicate {
        out["status"] = json!("duplicate");
        Ok(SubmitOutcome::Duplicate(out))
    } else {
        Ok(SubmitOutcome::Saved(out))
    }
}

/// HTTP status a kiosk gets when an entry needs e-sign right now (PIN / kiosk identity) and e-sign cannot be
/// reached. Not 502/503/504: the player would spool those and resend, and a PIN must never be kept.
pub(crate) const SIGNING_UNAVAILABLE: StatusCode = StatusCode::FAILED_DEPENDENCY;

pub(crate) fn signing_unavailable(reason: &str) -> Response {
    log::warn!("e-sign bridge: refused a live-identity entry: {reason}");
    (SIGNING_UNAVAILABLE, Json(json!({
        "error": "Signing is unavailable right now: the e-signature server cannot be reached. Nothing was saved; please try again in a few minutes.",
        "code": "signing_unavailable",
    }))).into_response()
}

/// One submission to an e-sign destination served by the bridge (a separate e-sign server).
///
/// * Delivered: e-sign's answer, recorded in `layout_deliveries` (draft / document ids for the status view).
/// * Refused by e-sign (wrong PIN, missing field, archived form): the error goes back to the kiosk; nothing is kept.
/// * E-sign unreachable: PIN / kiosk-identity entries are refused with "signing unavailable" (424); anonymous and
///   external entries are kept (without any PIN) and retried with back-off, and the kiosk shows its thank-you.
pub(crate) async fn bridge_submit(repo: &ClientRepository, p: SubmitPayload, revision: i64, capture: &Value, address: Option<&str>) -> Result<SubmitOutcome, Response> {
    use crate::esign_bridge::BridgeError;
    let live = crate::esign_bridge::needs_live_esign(capture);
    let dest = "esign";
    match crate::esign_bridge::send_entry(repo, &p, revision, capture, address).await {
        Ok((v, dup)) => {
            let _ = insert_row(repo, &p, revision, dest, "pending", "{}", Some(&ts_in(60))).await;
            mark_delivered(repo, &p.id, dest, &v).await;
            Ok(if dup { SubmitOutcome::Duplicate(v) } else { SubmitOutcome::Saved(v) })
        }
        Err(BridgeError::Refused(status, v)) => {
            let code = StatusCode::from_u16(status).unwrap_or(StatusCode::UNPROCESSABLE_ENTITY);
            // 429 is "too many attempts" (PIN lockout): show it, do not queue it.
            let body = if v.is_object() { v } else { json!({"error": "The e-signature server refused this entry"}) };
            Err((if code == StatusCode::TOO_MANY_REQUESTS { StatusCode::UNPROCESSABLE_ENTITY } else { code }, Json(body)).into_response())
        }
        Err(e) if live => Err(signing_unavailable(&e.message())),
        Err(e) => {
            let reason = e.message();
            let counts = matches!(e, BridgeError::Unavailable(_));
            let wait = if counts { bridge_backoff(1) } else { 120 };
            let mut kept = strip_secrets(&p);
            kept.widget_values = Map::new();
            let stored = Stored { payload: Some(kept), verified: true, address: address.map(str::to_string), row: vec![], bridge: true };
            let fresh = insert_row(repo, &p, revision, dest, "pending", &serde_json::to_string(&stored).unwrap_or_default(), Some(&ts_in(wait))).await.map_err(|e| OpError::Internal(e).into_response())?;
            if fresh { mark_retry(repo, &p.id, dest, &reason, &ts_in(wait), counts).await; }
            log::info!("e-sign bridge: kept entry {} for later ({reason})", p.id);
            let out = json!({"status": "saved", "id": p.id, "queued": true, "queue_reason": reason, "layout_revision": revision,
                "message": "Saved. It will be sent to the e-signature server as soon as it is reachable."});
            Ok(if fresh { SubmitOutcome::Saved(out) } else { SubmitOutcome::Duplicate(out) })
        }
    }
}

async fn current_status(repo: &ClientRepository, record: &str, dest: &str) -> String {
    let s = q(repo, "SELECT status FROM layout_deliveries WHERE record_id = ?1 AND destination = ?2", &[DVal::t(record), DVal::t(dest)]).await.ok().and_then(|r| r.first().map(|r| r[0].s())).unwrap_or_else(|| "queued".into());
    if s == "pending" { "queued".into() } else { s }
}

// ── Test without writing ─────────────────────────────────────────────────────

/// What a real submission would do, for the editor preview.
/// Nothing is stored, sent or counted.
pub(crate) async fn test_submit(repo: &ClientRepository, p: &SubmitPayload) -> Result<Value, Response> {
    let deny = |code: StatusCode, msg: &str| (code, Json(json!({"error": msg}))).into_response();
    let mut layout = repo.get_layout(&p.layout_id).await.map_err(|e| OpError::Internal(e).into_response())?.ok_or_else(|| deny(StatusCode::NOT_FOUND, "Layout not found"))?;
    crate::interactive_data::attach_data_capture(repo, &mut layout).await.map_err(|e| e.into_response())?;
    let capture = layout.data_capture.clone().ok_or_else(|| deny(StatusCode::CONFLICT, "This layout does not send its data anywhere yet. Choose a destination under Properties."))?;
    let snapshot = serde_json::to_value(&layout).unwrap_or(Value::Null);
    let required_errors = crate::interactive_data::required_widget_errors(&snapshot, p);
    if !required_errors.is_empty() {
        return Err(crate::interactive_data::required_widget_refusal(&required_errors));
    }
    let legacy = capture.get("destinations").is_none() && p.widget_values.is_empty();
    let wv = widget_values(p, &capture);
    let mut entries = entries_of(&capture);
    entries.sort_by_key(|e| match entry_id(e).as_str() { "esign" => 0, "data" => 1, _ => 2 });
    let payload_for = |entry: &Value| -> SubmitPayload {
        if legacy { return p.clone(); }
        let mut q = p.clone();
        q.values = dest_values(&wv, entry);
        q.widget_values = Map::new();
        q
    };
    // The same up-front checks as a real submission.
    let mut errors: Vec<FieldError> = Vec::new();
    for entry in entries.iter().filter(|e| entry_id(e) == "data") {
        let fields = version_fields(repo, entry["table_id"].as_str().unwrap_or(""), entry["schema_version"].as_i64().unwrap_or(0)).await.map_err(|e| OpError::Internal(e).into_response())?.unwrap_or_default();
        if let Err(list) = check_submitted(repo, &fields, &payload_for(entry).values).await {
            for mut e in list {
                if !legacy { if let Some(w) = widget_for_key(entry, &e.key) { e.key = format!("w:{w}"); } }
                errors.push(e);
            }
        }
    }
    if !errors.is_empty() {
        return Err((StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": "Please check the highlighted fields", "errors": errors}))).into_response());
    }
    let mut base = json!({"test": true, "status": "saved", "message": "Test only. Nothing was stored or sent."});
    let mut results: Vec<Value> = Vec::new();
    for entry in &entries {
        let id = entry_id(entry);
        match id.as_str() {
            "esign" => {
                let dry = if is_bridge(entry) {
                    match crate::esign_bridge::dry_run(repo, &payload_for(entry), p.layout_revision.unwrap_or(0), entry).await {
                        Ok(v) => Ok(v),
                        Err(crate::esign_bridge::BridgeError::Refused(status, v)) => Err((StatusCode::from_u16(status).unwrap_or(StatusCode::UNPROCESSABLE_ENTITY), Json(v)).into_response()),
                        Err(e) => Err((StatusCode::BAD_GATEWAY, Json(json!({"error": format!("E-signature test: {}", e.message())}))).into_response()),
                    }
                } else {
                    // Published for the built-in e-sign add-on, which was removed in 0.1.20.
                    Err((StatusCode::CONFLICT, Json(json!({"error": crate::interactive_data::BUILTIN_ESIGN_REMOVED}))).into_response())
                };
                let v = match dry {
                    Ok(v) => v,
                    Err(resp) => return Err(if legacy { resp } else { remap_response(resp, entry).await }),
                };
                results.push(json!({"destination": "esign", "label": dest_label("esign"), "status": v["status"], "message": v["message"]}));
                base = v;
            }
            "data" => results.push(json!({"destination": "data", "label": dest_label("data"), "status": "would_save",
                "message": format!("Would save one record to the table “{}”. Nothing was stored.", entry["table_name"].as_str().unwrap_or(""))})),
            _ => {
                let row = google_row(entry, &wv, p);
                let mut headers: Vec<String> = entry["columns"].as_array().map(|c| c.iter().map(|c| c["header"].as_str().unwrap_or("").to_string()).collect()).unwrap_or_default();
                if entry["include_meta"].as_bool().unwrap_or(true) { headers.extend(META_HEADERS.iter().map(|s| s.to_string())); }
                let connected = google_status(repo).await.configured;
                results.push(json!({"destination": "google", "label": dest_label("google"), "status": "would_send", "headers": headers, "row": row,
                    "message": format!("Would add a row to “{}”{}. Nothing was sent.", entry["sheet"].as_str().unwrap_or(""), if connected { "" } else { " once Google is connected (it is not yet)" })}));
            }
        }
    }
    if entries.len() > 1 { base["message"] = json!("Test only. Nothing was stored, sent or emailed to any destination."); }
    base["test"] = json!(true);
    base["deliveries"] = Value::Array(results);
    Ok(base)
}

pub(crate) async fn test_submit_handler(State(repo): State<ClientRepository>, Path(id): Path<String>, Json(mut p): Json<SubmitPayload>) -> Response {
    p.layout_id = id;
    match test_submit(&repo, &p).await { Ok(v) => Json(v).into_response(), Err(r) => r }
}

// ── Admin: status, retry, Google connection ──────────────────────────────────

fn public_row(r: &[DVal]) -> Value {
    json!({"id": r[0].s(), "record_id": r[1].s(), "layout_id": r[2].s(), "layout_revision": r[3].int(), "destination": r[4].s(), "label": dest_label(&r[4].s()),
        "status": r[5].s(), "attempts": r[6].int().unwrap_or(0), "last_error": r[7].text(), "created_at": r[9].s()})
}

pub(crate) async fn deliveries_for(repo: &ClientRepository, record_ids: &[String]) -> HashMap<String, Vec<Value>> {
    let mut out: HashMap<String, Vec<Value>> = HashMap::new();
    for chunk in record_ids.chunks(200) {
        if chunk.is_empty() { continue; }
        let marks: Vec<String> = (1..=chunk.len()).map(|i| format!("?{i}")).collect();
        let params: Vec<DVal> = chunk.iter().map(DVal::t).collect();
        let rows = q(repo, &format!("SELECT {DELIVERY_COLS} FROM layout_deliveries WHERE record_id IN ({}) ORDER BY destination", marks.join(", ")), &params).await.unwrap_or_default();
        for r in rows { out.entry(r[1].s()).or_default().push(public_row(&r)); }
    }
    out
}

pub(crate) async fn deliveries_handler(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    let rows = q(&repo, &format!("SELECT {DELIVERY_COLS} FROM layout_deliveries WHERE layout_id = ?1 ORDER BY created_at DESC LIMIT 100"), &[DVal::t(&id)]).await.map_err(OpError::Internal)?;
    let counts = q(&repo, "SELECT destination, status, COUNT(*) FROM layout_deliveries WHERE layout_id = ?1 GROUP BY destination, status", &[DVal::t(&id)]).await.map_err(OpError::Internal)?;
    let mut summary = Map::new();
    for c in counts {
        let e = summary.entry(c[0].s()).or_insert_with(|| json!({"delivered": 0, "pending": 0, "failed": 0}));
        e[c[1].s()] = json!(c[2].int().unwrap_or(0));
    }
    Ok(Json(json!({"summary": summary, "items": rows.iter().map(|r| public_row(r)).collect::<Vec<_>>()})))
}

pub(crate) async fn retry_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    let rows = q(&repo, &format!("SELECT {DELIVERY_COLS} FROM layout_deliveries WHERE id = ?1"), &[DVal::t(&id)]).await.map_err(OpError::Internal)?;
    let Some(r) = rows.first() else { return Err(OpError::NotFound("Delivery not found".into())) };
    if r[5].s() == "delivered" { return Err(OpError::Conflict("This one was already delivered".into())); }
    let d = delivery_from(r);
    x(&repo, "UPDATE layout_deliveries SET status = 'pending', next_attempt_at = NULL, updated_at = ?2 WHERE id = ?1 AND status <> 'delivered'", &[DVal::t(&id), DVal::t(ts())]).await.map_err(OpError::Internal)?;
    let status = if claim(&repo, &d.record_id, &d.destination).await { run_row(&repo, &d).await.to_string() } else { "queued".to_string() };
    let _ = tx(&repo, &[audit_stmt(Some(&principal.username), "delivery.retry", None, Some(&d.record_id), &json!({"destination": d.destination, "layout": d.layout_id}))]).await;
    let row = q(&repo, &format!("SELECT {DELIVERY_COLS} FROM layout_deliveries WHERE id = ?1"), &[DVal::t(&id)]).await.map_err(OpError::Internal)?;
    Ok(Json(json!({"status": status, "delivery": row.first().map(|r| public_row(r))})))
}

pub(crate) async fn google_get_handler(State(repo): State<ClientRepository>) -> Json<Value> {
    Json(json!({"google": google_status(&repo).await, "help": "Create a service account in Google Cloud, turn on the Google Sheets API, create a JSON key, paste it here, then share each spreadsheet with the service account's email address as an editor."}))
}

#[derive(Deserialize)]
pub(crate) struct GoogleKeyPayload { service_account_json: String }

pub(crate) async fn google_put_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Json(p): Json<GoogleKeyPayload>) -> Result<Json<Value>, OpError> {
    if p.service_account_json.len() > 20_000 { return Err(OpError::Invalid("That file is too big to be a key".into())); }
    let sa = parse_service_account(&p.service_account_json).map_err(OpError::Invalid)?;
    let path = service_account_path();
    if let Some(dir) = path.parent() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        { use std::os::unix::fs::DirBuilderExt; builder.mode(0o700); }
        builder.create(dir).map_err(|e| OpError::Internal(e.to_string()))?;
    }
    let tmp = path.with_extension("tmp");
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        { use std::os::unix::fs::OpenOptionsExt; opts.mode(0o600); }
        let mut f = opts.open(&tmp).map_err(|e| OpError::Internal(e.to_string()))?;
        f.write_all(p.service_account_json.as_bytes()).map_err(|e| OpError::Internal(e.to_string()))?;
    }
    std::fs::rename(&tmp, &path).map_err(|e| OpError::Internal(e.to_string()))?;
    if let Ok(mut g) = TOKEN.lock() { *g = None; }
    let _ = tx(&repo, &[audit_stmt(Some(&principal.username), "google.connect", None, None, &json!({"client_email": sa.client_email}))]).await;
    Ok(Json(json!({"google": google_status(&repo).await})))
}

pub(crate) async fn google_delete_handler(State(repo): State<ClientRepository>, Extension(principal): Principal) -> Json<Value> {
    let _ = std::fs::remove_file(service_account_path());
    if let Ok(mut g) = TOKEN.lock() { *g = None; }
    let _ = tx(&repo, &[audit_stmt(Some(&principal.username), "google.disconnect", None, None, &json!({}))]).await;
    Json(json!({"google": google_status(&repo).await}))
}

#[derive(Deserialize)]
pub(crate) struct GoogleCheckPayload { spreadsheet: String, #[serde(default)] sheet: Option<String> }

pub(crate) async fn google_check_handler(Json(p): Json<GoogleCheckPayload>) -> Response {
    let id = match spreadsheet_id(&p.spreadsheet) { Ok(i) if !i.is_empty() => i, Ok(_) => return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": "Paste the spreadsheet link first"}))).into_response(), Err(e) => return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": e}))).into_response() };
    match google_check(&id, p.sheet.as_deref().unwrap_or("Sheet1")).await { Ok(v) => Json(v).into_response(), Err(e) => google_response(e) }
}

#[cfg(test)]
#[path = "destinations_tests.rs"]
mod tests;
