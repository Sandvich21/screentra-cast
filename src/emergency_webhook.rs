//! Signed emergency webhook ingest and admin integration management.
//!
//! External systems POST `/api/emergency/webhook/{id}` (or `/api/emergency/webhook`
//! with `X-Screentra-Webhook-Id`) using HMAC-SHA256 over
//! `timestamp + "." + nonce + "." + raw_body`. Secrets are AES-256-GCM sealed
//! with `emergency-webhook.key`, the same wrapping-key pattern as Google
//! Directory. HMAC verification needs the original secret, so it is encrypted
//! rather than hashed.

use axum::{
    body::Bytes,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode},
    response::Json as AxumJson,
    Extension,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use hmac::{Hmac, Mac};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::Sha256;
use std::path::{Path as FsPath, PathBuf};
use std::sync::OnceLock;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::api::ClientRepository;
use crate::emergency::{
    self, alert_to_json, clear_alert_record, create_alert_record, http_error, internal,
    load_alert_rows, template_by_id, CreateAlertSpec, EmergencyAlertRow, SCOPE_ALL, SCOPE_CLIENTS,
    SOURCE_WEBHOOK,
};
use crate::middleware::AuthenticatedPrincipal;
use crate::rate_limit::{Decision, Policy, RateLimiter};

type HmacSha256 = Hmac<Sha256>;

pub const MAX_BODY_BYTES: usize = 64 * 1024;
pub const TIMESTAMP_WINDOW_SECS: i64 = 300;
pub const NONCE_RETENTION_SECS: i64 = 600;
const POLICY_WEBHOOK: Policy = Policy::new(10, std::time::Duration::from_secs(60));
const POLICY_WEBHOOK_IP: Policy = Policy::new(60, std::time::Duration::from_secs(60));
const HEADER_TIMESTAMP: &str = "x-screentra-timestamp";
const HEADER_NONCE: &str = "x-screentra-nonce";
const HEADER_SIGNATURE: &str = "x-screentra-signature";
const HEADER_WEBHOOK_ID: &str = "x-screentra-webhook-id";
const ALLOWED_ACTIONS: &[&str] = &["trigger", "clear"];
const ALLOWED_SEVERITIES: &[&str] = &["info", "warning", "high", "critical"];

static LIMITER: OnceLock<RateLimiter> = OnceLock::new();

fn limiter() -> &'static RateLimiter {
    LIMITER.get_or_init(RateLimiter::new)
}

#[derive(Debug, Clone)]
struct WebhookRow {
    id: String,
    name: String,
    secret_ciphertext: String,
    enabled: bool,
    allowed_templates: Option<String>,
    allowed_actions: String,
    allow_clear_any: bool,
    default_target_scope: String,
    default_target_value: Option<String>,
    max_priority: i32,
    created_by: Option<String>,
    created_at: String,
    last_used_at: Option<String>,
    rotated_at: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateWebhookRequest {
    pub name: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub allowed_templates: Option<Vec<String>>,
    #[serde(default)]
    pub allowed_actions: Option<Vec<String>>,
    #[serde(default)]
    pub allow_clear_any: Option<bool>,
    #[serde(default)]
    pub default_target_scope: Option<String>,
    #[serde(default)]
    pub default_target_value: Option<String>,
    #[serde(default)]
    pub max_priority: Option<i32>,
}

#[derive(Debug, Deserialize)]
pub struct PatchWebhookRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub allowed_templates: Option<Vec<String>>,
    #[serde(default)]
    pub allowed_actions: Option<Vec<String>>,
    #[serde(default)]
    pub allow_clear_any: Option<bool>,
    #[serde(default)]
    pub default_target_scope: Option<String>,
    #[serde(default)]
    pub default_target_value: Option<String>,
    #[serde(default)]
    pub max_priority: Option<i32>,
}

#[derive(Debug, Deserialize)]
struct WebhookBody {
    action: String,
    #[serde(default)]
    template: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    severity: Option<String>,
    #[serde(default)]
    targets: Option<Value>,
    #[serde(default)]
    expires_in_seconds: Option<i64>,
    #[serde(default)]
    alert_id: Option<String>,
    #[serde(default)]
    external_id: Option<String>,
}

fn store(repository: &ClientRepository) -> std::sync::Arc<crate::postgres::PostgresStore> {
    emergency::store(repository)
}

fn admin_only(principal: &AuthenticatedPrincipal) -> Result<(), (StatusCode, String)> {
    if principal.role == "admin" {
        Ok(())
    } else {
        Err(http_error(
            StatusCode::FORBIDDEN,
            "Only an administrator can manage emergency webhooks",
        ))
    }
}

fn webhook_public(row: &WebhookRow) -> Value {
    json!({
        "id": row.id,
        "name": row.name,
        "enabled": row.enabled,
        "allowed_templates": parse_string_list(row.allowed_templates.as_deref()),
        "allowed_actions": parse_string_list(Some(&row.allowed_actions)).unwrap_or_else(|| {
            vec!["trigger".into(), "clear".into()]
        }),
        "allow_clear_any": row.allow_clear_any,
        "default_target_scope": row.default_target_scope,
        "default_target_value": row.default_target_value,
        "max_priority": row.max_priority,
        "created_by": row.created_by,
        "created_at": row.created_at,
        "last_used_at": row.last_used_at,
        "rotated_at": row.rotated_at,
        "secret_set": true,
    })
}

fn parse_string_list(raw: Option<&str>) -> Option<Vec<String>> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    serde_json::from_str::<Vec<String>>(raw).ok()
}

fn encode_string_list(values: &[String]) -> String {
    serde_json::to_string(values).unwrap_or_else(|_| "[]".into())
}

async fn audit_webhook(
    repository: &ClientRepository,
    actor: Option<&str>,
    role: Option<&str>,
    event: &str,
    target: &str,
    outcome: &str,
    detail: Value,
) {
    let _ = repository
        .record_audit_event(
            actor,
            role,
            event,
            Some(target),
            outcome,
            Some(&detail.to_string()),
            &Utc::now().to_rfc3339(),
        )
        .await;
}

fn key_path() -> PathBuf {
    #[cfg(test)]
    {
        static PATH: OnceLock<PathBuf> = OnceLock::new();
        return PATH
            .get_or_init(|| {
                std::env::temp_dir().join(format!(
                    "screentra-emg-webhook-test-{}.key",
                    std::process::id()
                ))
            })
            .clone();
    }
    #[cfg(not(test))]
    {
        if let Some(path) = std::env::var("SCREENTRA_EMERGENCY_WEBHOOK_KEY_FILE")
            .ok()
            .filter(|p| !p.trim().is_empty())
        {
            return PathBuf::from(path);
        }
        crate::addons::data_dir().join("emergency-webhook.key")
    }
}

fn load_wrapping_key() -> Result<[u8; 32], String> {
    let path = key_path();
    if path.exists() {
        return read_wrapping_key(&path);
    }
    create_wrapping_key(&path)
}

fn read_wrapping_key(path: &FsPath) -> Result<[u8; 32], String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            if meta.permissions().mode() & 0o077 != 0 {
                log::warn!(
                    "emergency webhook key {} was readable by other users; setting mode 0600",
                    path.display()
                );
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let bytes = URL_SAFE_NO_PAD
        .decode(text.trim().as_bytes())
        .map_err(|_| "emergency webhook key file is not valid".to_string())?;
    bytes
        .try_into()
        .map_err(|_| "emergency webhook key file is not 32 bytes".to_string())
}

fn create_wrapping_key(path: &FsPath) -> Result<[u8; 32], String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let mut key = [0u8; 32];
    SystemRandom::new()
        .fill(&mut key)
        .map_err(|_| "could not generate the emergency webhook key".to_string())?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(mut file) => {
            use std::io::Write;
            file.write_all(format!("{}\n", URL_SAFE_NO_PAD.encode(key)).as_bytes())
                .and_then(|_| file.sync_all())
                .map_err(|e| format!("write {}: {e}", path.display()))?;
            Ok(key)
        }
        Err(_) if path.exists() => read_wrapping_key(path),
        Err(e) => Err(format!("create {}: {e}", path.display())),
    }
}

fn aead(key: &[u8; 32]) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("32-byte AES key"))
}

pub fn seal_secret(plaintext: &str) -> Result<String, String> {
    use base64::engine::general_purpose::STANDARD;
    let key = load_wrapping_key()?;
    let mut nonce_bytes = [0u8; 12];
    SystemRandom::new()
        .fill(&mut nonce_bytes)
        .map_err(|_| "could not generate a nonce".to_string())?;
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let mut body = plaintext.as_bytes().to_vec();
    aead(&key)
        .seal_in_place_append_tag(nonce, Aad::from(b"screentra-emg-webhook-v1"), &mut body)
        .map_err(|_| "could not encrypt the secret".to_string())?;
    let mut out = Vec::with_capacity(1 + 12 + body.len());
    out.push(1);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&body);
    Ok(STANDARD.encode(out))
}

pub fn open_secret(ciphertext: &str) -> Result<String, String> {
    use base64::engine::general_purpose::STANDARD;
    let raw = STANDARD
        .decode(ciphertext.trim().as_bytes())
        .map_err(|_| "stored secret is corrupt".to_string())?;
    if raw.len() < 1 + 12 + 16 || raw[0] != 1 {
        return Err("stored secret is corrupt".into());
    }
    let key = load_wrapping_key()?;
    let nonce_bytes: [u8; 12] = raw[1..13]
        .try_into()
        .map_err(|_| "stored secret is corrupt".to_string())?;
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let mut body = raw[13..].to_vec();
    let plain = aead(&key)
        .open_in_place(nonce, Aad::from(b"screentra-emg-webhook-v1"), &mut body)
        .map_err(|_| "stored secret could not be decrypted".to_string())?;
    String::from_utf8(plain.to_vec()).map_err(|_| "stored secret is corrupt".to_string())
}

fn generate_secret() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "could not generate a webhook secret".to_string())?;
    Ok(hex_encode(&bytes))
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

fn hex_decode(value: &str) -> Option<Vec<u8>> {
    if value.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(value.len() / 2);
    let bytes = value.as_bytes();
    for chunk in bytes.chunks(2) {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub fn sign_payload(secret: &str, timestamp: &str, nonce: &str, body: &[u8]) -> String {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(secret.as_bytes())
        .expect("HMAC accepts any key length");
    mac.update(timestamp.as_bytes());
    mac.update(b".");
    mac.update(nonce.as_bytes());
    mac.update(b".");
    mac.update(body);
    format!("sha256={}", hex_encode(&mac.finalize().into_bytes()))
}

pub fn verify_signature(
    secret: &str,
    timestamp: &str,
    nonce: &str,
    body: &[u8],
    header: &str,
) -> bool {
    let Some(hex) = header.strip_prefix("sha256=") else {
        return false;
    };
    let Some(provided) = hex_decode(hex) else {
        return false;
    };
    let expected = sign_payload(secret, timestamp, nonce, body);
    let Some(expected_bytes) = expected.strip_prefix("sha256=").and_then(hex_decode) else {
        return false;
    };
    if provided.len() != expected_bytes.len() {
        let _ = provided.ct_eq(&provided);
        return false;
    }
    provided.ct_eq(&expected_bytes).into()
}

pub fn timestamp_within_window(timestamp: &str, now_unix: i64) -> bool {
    let Ok(ts) = timestamp.parse::<i64>() else {
        return false;
    };
    (now_unix - ts).abs() <= TIMESTAMP_WINDOW_SECS
}

fn valid_nonce(nonce: &str) -> bool {
    let len = nonce.len();
    (8..=128).contains(&len)
        && nonce
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

async fn load_webhooks(repository: &ClientRepository) -> Result<Vec<WebhookRow>, String> {
    let rows = store(repository)
        .db()
        .await?
        .query(
            "SELECT id, name, secret_ciphertext, enabled, allowed_templates, allowed_actions, allow_clear_any, default_target_scope, default_target_value, max_priority, created_by, created_at, last_used_at, rotated_at FROM emergency_webhooks ORDER BY created_at DESC, name",
            &[],
        )
        .await
        .map_err(|error| format!("list emergency webhooks: {error}"))?;
    rows.into_iter().map(row_to_webhook).collect()
}

async fn load_webhook(
    repository: &ClientRepository,
    id: &str,
) -> Result<Option<WebhookRow>, String> {
    let rows = store(repository)
        .db()
        .await?
        .query(
            "SELECT id, name, secret_ciphertext, enabled, allowed_templates, allowed_actions, allow_clear_any, default_target_scope, default_target_value, max_priority, created_by, created_at, last_used_at, rotated_at FROM emergency_webhooks WHERE id=$1",
            &[&id],
        )
        .await
        .map_err(|error| format!("load emergency webhook: {error}"))?;
    rows.into_iter().next().map(row_to_webhook).transpose()
}

fn row_to_webhook(row: tokio_postgres::Row) -> Result<WebhookRow, String> {
    Ok(WebhookRow {
        id: row.try_get(0).map_err(|e| e.to_string())?,
        name: row.try_get(1).map_err(|e| e.to_string())?,
        secret_ciphertext: row.try_get(2).map_err(|e| e.to_string())?,
        enabled: row.try_get(3).map_err(|e| e.to_string())?,
        allowed_templates: row.try_get(4).map_err(|e| e.to_string())?,
        allowed_actions: row.try_get(5).map_err(|e| e.to_string())?,
        allow_clear_any: row.try_get(6).map_err(|e| e.to_string())?,
        default_target_scope: row.try_get(7).map_err(|e| e.to_string())?,
        default_target_value: row.try_get(8).map_err(|e| e.to_string())?,
        max_priority: row.try_get(9).map_err(|e| e.to_string())?,
        created_by: row.try_get(10).map_err(|e| e.to_string())?,
        created_at: row.try_get(11).map_err(|e| e.to_string())?,
        last_used_at: row.try_get(12).map_err(|e| e.to_string())?,
        rotated_at: row.try_get(13).map_err(|e| e.to_string())?,
    })
}

fn normalize_name(name: &str) -> Result<String, (StatusCode, String)> {
    let name = name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err(http_error(StatusCode::BAD_REQUEST, "invalid webhook name"));
    }
    Ok(name.to_string())
}

fn normalize_templates(
    templates: Option<Vec<String>>,
) -> Result<Option<String>, (StatusCode, String)> {
    let Some(templates) = templates else {
        return Ok(None);
    };
    if templates.is_empty() {
        return Ok(None);
    }
    let mut cleaned = Vec::new();
    for item in templates {
        let id = item.trim();
        if template_by_id(id).is_none() {
            return Err(http_error(StatusCode::BAD_REQUEST, "unknown template"));
        }
        if !cleaned.iter().any(|existing| existing == id) {
            cleaned.push(id.to_string());
        }
    }
    Ok(Some(encode_string_list(&cleaned)))
}

fn normalize_actions(actions: Option<Vec<String>>) -> Result<String, (StatusCode, String)> {
    let actions = actions.unwrap_or_else(|| vec!["trigger".into(), "clear".into()]);
    if actions.is_empty() {
        return Err(http_error(
            StatusCode::BAD_REQUEST,
            "allowed_actions is required",
        ));
    }
    let mut cleaned = Vec::new();
    for item in actions {
        let action = item.trim();
        if !ALLOWED_ACTIONS.contains(&action) {
            return Err(http_error(StatusCode::BAD_REQUEST, "invalid action"));
        }
        if !cleaned.iter().any(|existing| existing == action) {
            cleaned.push(action.to_string());
        }
    }
    Ok(encode_string_list(&cleaned))
}

fn normalize_scope(scope: Option<&str>) -> Result<String, (StatusCode, String)> {
    let scope = scope.unwrap_or(SCOPE_ALL).trim();
    if scope != SCOPE_ALL && scope != SCOPE_CLIENTS {
        return Err(http_error(StatusCode::BAD_REQUEST, "invalid target_scope"));
    }
    Ok(scope.to_string())
}

fn normalize_target_value(
    scope: &str,
    value: Option<&str>,
) -> Result<Option<String>, (StatusCode, String)> {
    if scope != SCOPE_CLIENTS {
        return Ok(None);
    }
    let raw = value.unwrap_or("").trim();
    if raw.is_empty() {
        return Err(http_error(
            StatusCode::BAD_REQUEST,
            "default_target_value is required when default_target_scope is clients",
        ));
    }
    let ids: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if ids.is_empty() || ids.iter().any(|id| id.len() > 128) {
        return Err(http_error(StatusCode::BAD_REQUEST, "invalid client_id"));
    }
    Ok(Some(ids.join(",")))
}

fn normalize_priority(value: Option<i32>) -> i32 {
    value.unwrap_or(100).clamp(0, 1000)
}

pub async fn list_webhooks(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<AuthenticatedPrincipal>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    admin_only(&principal)?;
    let rows = load_webhooks(&repository).await.map_err(|_| internal())?;
    Ok(AxumJson(json!({
        "webhooks": rows.iter().map(webhook_public).collect::<Vec<_>>(),
    })))
}

pub async fn create_webhook(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<AuthenticatedPrincipal>,
    axum::Json(payload): axum::Json<CreateWebhookRequest>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    admin_only(&principal)?;
    let name = normalize_name(&payload.name)?;
    let allowed_templates = normalize_templates(payload.allowed_templates)?;
    let allowed_actions = normalize_actions(payload.allowed_actions)?;
    let scope = normalize_scope(payload.default_target_scope.as_deref())?;
    let target_value = normalize_target_value(&scope, payload.default_target_value.as_deref())?;
    let max_priority = normalize_priority(payload.max_priority);
    let enabled = payload.enabled.unwrap_or(true);
    let allow_clear_any = payload.allow_clear_any.unwrap_or(false);
    let secret = generate_secret().map_err(|_| internal())?;
    let ciphertext = seal_secret(&secret).map_err(|_| internal())?;
    let id = format!("ewh-{}", Uuid::new_v4().simple());
    let now = Utc::now().to_rfc3339();
    let db = store(&repository).db().await.map_err(|_| internal())?;
    db.execute(
        "INSERT INTO emergency_webhooks (id, name, secret_ciphertext, enabled, allowed_templates, allowed_actions, allow_clear_any, default_target_scope, default_target_value, max_priority, created_by, created_at, last_used_at, rotated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,NULL,NULL)",
        &[
            &id,
            &name,
            &ciphertext,
            &enabled,
            &allowed_templates,
            &allowed_actions,
            &allow_clear_any,
            &scope,
            &target_value,
            &max_priority,
            &principal.username,
            &now,
        ],
    )
    .await
    .map_err(|_| http_error(StatusCode::CONFLICT, "webhook name already exists"))?;
    audit_webhook(
        &repository,
        Some(&principal.username),
        Some(&principal.role),
        "emergency.webhook.create",
        &id,
        "ok",
        json!({ "name": name, "enabled": enabled }),
    )
    .await;
    let row = load_webhook(&repository, &id)
        .await
        .map_err(|_| internal())?
        .ok_or_else(internal)?;
    let mut body = webhook_public(&row);
    if let Some(object) = body.as_object_mut() {
        object.insert("secret".into(), json!(secret));
    }
    Ok(AxumJson(body))
}

pub async fn patch_webhook(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<AuthenticatedPrincipal>,
    Path(id): Path<String>,
    axum::Json(payload): axum::Json<PatchWebhookRequest>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    admin_only(&principal)?;
    let mut row = load_webhook(&repository, &id)
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| http_error(StatusCode::NOT_FOUND, "webhook not found"))?;
    if let Some(name) = payload.name.as_deref() {
        row.name = normalize_name(name)?;
    }
    if let Some(enabled) = payload.enabled {
        row.enabled = enabled;
    }
    if payload.allowed_templates.is_some() {
        row.allowed_templates = normalize_templates(payload.allowed_templates)?;
    }
    if payload.allowed_actions.is_some() {
        row.allowed_actions = normalize_actions(payload.allowed_actions)?;
    }
    if let Some(allow) = payload.allow_clear_any {
        row.allow_clear_any = allow;
    }
    if payload.default_target_scope.is_some() || payload.default_target_value.is_some() {
        let scope = normalize_scope(
            payload
                .default_target_scope
                .as_deref()
                .or(Some(row.default_target_scope.as_str())),
        )?;
        let value = payload
            .default_target_value
            .as_deref()
            .or(row.default_target_value.as_deref());
        row.default_target_scope = scope.clone();
        row.default_target_value = normalize_target_value(&scope, value)?;
    }
    if let Some(priority) = payload.max_priority {
        row.max_priority = normalize_priority(Some(priority));
    }
    let db = store(&repository).db().await.map_err(|_| internal())?;
    db.execute(
        "UPDATE emergency_webhooks SET name=$1, enabled=$2, allowed_templates=$3, allowed_actions=$4, allow_clear_any=$5, default_target_scope=$6, default_target_value=$7, max_priority=$8 WHERE id=$9",
        &[
            &row.name,
            &row.enabled,
            &row.allowed_templates,
            &row.allowed_actions,
            &row.allow_clear_any,
            &row.default_target_scope,
            &row.default_target_value,
            &row.max_priority,
            &id,
        ],
    )
    .await
    .map_err(|_| http_error(StatusCode::CONFLICT, "webhook name already exists"))?;
    audit_webhook(
        &repository,
        Some(&principal.username),
        Some(&principal.role),
        "emergency.webhook.update",
        &id,
        "ok",
        json!({ "name": row.name, "enabled": row.enabled }),
    )
    .await;
    let updated = load_webhook(&repository, &id)
        .await
        .map_err(|_| internal())?
        .ok_or_else(internal)?;
    Ok(AxumJson(webhook_public(&updated)))
}

pub async fn rotate_webhook(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    admin_only(&principal)?;
    let _ = load_webhook(&repository, &id)
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| http_error(StatusCode::NOT_FOUND, "webhook not found"))?;
    let secret = generate_secret().map_err(|_| internal())?;
    let ciphertext = seal_secret(&secret).map_err(|_| internal())?;
    let now = Utc::now().to_rfc3339();
    let db = store(&repository).db().await.map_err(|_| internal())?;
    db.execute(
        "UPDATE emergency_webhooks SET secret_ciphertext=$1, rotated_at=$2 WHERE id=$3",
        &[&ciphertext, &now, &id],
    )
    .await
    .map_err(|_| internal())?;
    audit_webhook(
        &repository,
        Some(&principal.username),
        Some(&principal.role),
        "emergency.webhook.rotate",
        &id,
        "ok",
        json!({ "rotated": true }),
    )
    .await;
    let row = load_webhook(&repository, &id)
        .await
        .map_err(|_| internal())?
        .ok_or_else(internal)?;
    let mut body = webhook_public(&row);
    if let Some(object) = body.as_object_mut() {
        object.insert("secret".into(), json!(secret));
    }
    Ok(AxumJson(body))
}

pub async fn delete_webhook(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    admin_only(&principal)?;
    let db = store(&repository).db().await.map_err(|_| internal())?;
    let deleted = db
        .execute("DELETE FROM emergency_webhooks WHERE id=$1", &[&id])
        .await
        .map_err(|_| internal())?;
    if deleted == 0 {
        return Err(http_error(StatusCode::NOT_FOUND, "webhook not found"));
    }
    audit_webhook(
        &repository,
        Some(&principal.username),
        Some(&principal.role),
        "emergency.webhook.delete",
        &id,
        "ok",
        json!({ "deleted": true }),
    )
    .await;
    Ok(AxumJson(json!({ "ok": true, "id": id })))
}

fn peer_ip(
    headers: &HeaderMap,
    conn: Option<Extension<ConnectInfo<std::net::SocketAddr>>>,
) -> String {
    let peer = conn.map(|Extension(ConnectInfo(addr))| addr.ip());
    crate::auth::client_ip(headers, peer)
}

pub async fn ingest_webhook_with_id(
    State(repository): State<ClientRepository>,
    Path(webhook_id): Path<String>,
    headers: HeaderMap,
    conn: Option<Extension<ConnectInfo<std::net::SocketAddr>>>,
    body: Bytes,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    ingest(
        &repository,
        &webhook_id,
        &headers,
        &body,
        &peer_ip(&headers, conn),
    )
    .await
}

pub async fn ingest_webhook(
    State(repository): State<ClientRepository>,
    headers: HeaderMap,
    conn: Option<Extension<ConnectInfo<std::net::SocketAddr>>>,
    body: Bytes,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    let webhook_id = header_str(&headers, HEADER_WEBHOOK_ID)
        .unwrap_or("")
        .trim()
        .to_string();
    if webhook_id.is_empty() {
        audit_webhook(
            &repository,
            None,
            Some("webhook"),
            "emergency.webhook.reject",
            "unknown",
            "rejected",
            json!({ "reason": "missing_webhook_id" }),
        )
        .await;
        return Err(http_error(StatusCode::UNAUTHORIZED, "unauthorized"));
    }
    ingest(
        &repository,
        &webhook_id,
        &headers,
        &body,
        &peer_ip(&headers, conn),
    )
    .await
}

async fn ingest(
    repository: &ClientRepository,
    webhook_id: &str,
    headers: &HeaderMap,
    body: &[u8],
    ip: &str,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    if body.len() > MAX_BODY_BYTES {
        audit_webhook(
            repository,
            None,
            Some("webhook"),
            "emergency.webhook.reject",
            webhook_id,
            "rejected",
            json!({ "reason": "body_too_large", "bytes": body.len() }),
        )
        .await;
        return Err(http_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload too large",
        ));
    }
    if matches!(
        limiter().check(&format!("webhook:{webhook_id}"), POLICY_WEBHOOK),
        Decision::Deny { .. }
    ) || matches!(
        limiter().check(&format!("webhook-ip:{ip}"), POLICY_WEBHOOK_IP),
        Decision::Deny { .. }
    ) {
        audit_webhook(
            repository,
            None,
            Some("webhook"),
            "emergency.webhook.reject",
            webhook_id,
            "rejected",
            json!({ "reason": "rate_limited" }),
        )
        .await;
        return Err(http_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate limit exceeded",
        ));
    }

    let timestamp = header_str(headers, HEADER_TIMESTAMP).unwrap_or("");
    let nonce = header_str(headers, HEADER_NONCE).unwrap_or("");
    let signature = header_str(headers, HEADER_SIGNATURE).unwrap_or("");
    if timestamp.is_empty() || nonce.is_empty() || signature.is_empty() || !valid_nonce(nonce) {
        return reject(
            repository,
            webhook_id,
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "bad_headers",
        )
        .await;
    }
    if !timestamp_within_window(timestamp, Utc::now().timestamp()) {
        return reject(
            repository,
            webhook_id,
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "timestamp_window",
        )
        .await;
    }

    let webhook = match load_webhook(repository, webhook_id).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return reject(
                repository,
                webhook_id,
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "unknown_webhook",
            )
            .await;
        }
        Err(_) => return Err(internal()),
    };
    if !webhook.enabled {
        return reject(
            repository,
            webhook_id,
            StatusCode::FORBIDDEN,
            "webhook disabled",
            "disabled",
        )
        .await;
    }
    let secret = match open_secret(&webhook.secret_ciphertext) {
        Ok(secret) => secret,
        Err(_) => {
            return reject(
                repository,
                webhook_id,
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "secret_unreadable",
            )
            .await;
        }
    };
    if !verify_signature(&secret, timestamp, nonce, body, signature) {
        return reject(
            repository,
            webhook_id,
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "bad_signature",
        )
        .await;
    }
    prune_nonces(repository).await;
    if !remember_nonce(repository, webhook_id, nonce).await? {
        return reject(
            repository,
            webhook_id,
            StatusCode::CONFLICT,
            "nonce already used",
            "nonce_replay",
        )
        .await;
    }

    let payload: WebhookBody = match serde_json::from_slice(body) {
        Ok(payload) => payload,
        Err(_) => {
            return reject(
                repository,
                webhook_id,
                StatusCode::BAD_REQUEST,
                "invalid json",
                "invalid_json",
            )
            .await;
        }
    };
    let action = payload.action.trim();
    let allowed_actions = parse_string_list(Some(&webhook.allowed_actions))
        .unwrap_or_else(|| vec!["trigger".into(), "clear".into()]);
    if !allowed_actions.iter().any(|item| item == action) {
        return reject(
            repository,
            webhook_id,
            StatusCode::FORBIDDEN,
            "action not allowed",
            "action_denied",
        )
        .await;
    }

    let result = match action {
        "trigger" => handle_trigger(repository, &webhook, &payload).await,
        "clear" => handle_clear(repository, &webhook, &payload).await,
        _ => Err(http_error(StatusCode::BAD_REQUEST, "invalid action")),
    };
    match result {
        Ok(value) => {
            touch_webhook(repository, webhook_id).await;
            audit_webhook(
                repository,
                Some(&webhook.name),
                Some("webhook"),
                "emergency.webhook.accept",
                webhook_id,
                "ok",
                json!({
                    "action": action,
                    "alert_id": value.get("id").cloned().unwrap_or(Value::Null),
                    "external_id": payload.external_id,
                    "template": payload.template,
                }),
            )
            .await;
            Ok(AxumJson(value))
        }
        Err(error) => {
            audit_webhook(
                repository,
                Some(&webhook.name),
                Some("webhook"),
                "emergency.webhook.reject",
                webhook_id,
                "rejected",
                json!({ "reason": error.1, "action": action }),
            )
            .await;
            Err(error)
        }
    }
}

async fn reject(
    repository: &ClientRepository,
    webhook_id: &str,
    status: StatusCode,
    message: &str,
    reason: &str,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    audit_webhook(
        repository,
        None,
        Some("webhook"),
        "emergency.webhook.reject",
        webhook_id,
        "rejected",
        json!({ "reason": reason }),
    )
    .await;
    Err(http_error(status, message))
}

async fn prune_nonces(repository: &ClientRepository) {
    let cutoff = (Utc::now() - chrono::Duration::seconds(NONCE_RETENTION_SECS)).to_rfc3339();
    if let Ok(db) = store(repository).db().await {
        let _ = db
            .execute(
                "DELETE FROM emergency_webhook_nonces WHERE seen_at < $1",
                &[&cutoff],
            )
            .await;
    }
}

async fn remember_nonce(
    repository: &ClientRepository,
    webhook_id: &str,
    nonce: &str,
) -> Result<bool, (StatusCode, String)> {
    let now = Utc::now().to_rfc3339();
    let db = store(repository).db().await.map_err(|_| internal())?;
    let inserted = db
        .execute(
            "INSERT INTO emergency_webhook_nonces (webhook_id, nonce, seen_at) VALUES ($1,$2,$3) ON CONFLICT DO NOTHING",
            &[&webhook_id, &nonce, &now],
        )
        .await
        .map_err(|_| internal())?;
    Ok(inserted > 0)
}

async fn touch_webhook(repository: &ClientRepository, webhook_id: &str) {
    let now = Utc::now().to_rfc3339();
    if let Ok(db) = store(repository).db().await {
        let _ = db
            .execute(
                "UPDATE emergency_webhooks SET last_used_at=$1 WHERE id=$2",
                &[&now, &webhook_id],
            )
            .await;
    }
}

fn parse_targets(
    webhook: &WebhookRow,
    targets: Option<&Value>,
) -> Result<(String, Vec<String>), (StatusCode, String)> {
    let allowed_clients = webhook
        .default_target_value
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    let (scope, client_ids) = match targets {
        None => {
            if webhook.default_target_scope == SCOPE_CLIENTS {
                (SCOPE_CLIENTS.to_string(), allowed_clients.clone())
            } else {
                (SCOPE_ALL.to_string(), Vec::new())
            }
        }
        Some(Value::String(value)) if value.trim() == "all" => (SCOPE_ALL.to_string(), Vec::new()),
        Some(Value::Array(items)) => {
            let mut ids = Vec::new();
            for item in items {
                let Some(id) = item
                    .as_str()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                else {
                    return Err(http_error(StatusCode::BAD_REQUEST, "invalid targets"));
                };
                ids.push(id.to_string());
            }
            if ids.is_empty() {
                return Err(http_error(StatusCode::BAD_REQUEST, "invalid targets"));
            }
            (SCOPE_CLIENTS.to_string(), ids)
        }
        _ => return Err(http_error(StatusCode::BAD_REQUEST, "invalid targets")),
    };
    if webhook.default_target_scope == SCOPE_CLIENTS {
        if scope == SCOPE_ALL {
            return Err(http_error(
                StatusCode::FORBIDDEN,
                "targets outside integration scope",
            ));
        }
        if client_ids
            .iter()
            .any(|id| !allowed_clients.iter().any(|allowed| allowed == id))
        {
            return Err(http_error(
                StatusCode::FORBIDDEN,
                "targets outside integration scope",
            ));
        }
    }
    Ok((scope, client_ids))
}

async fn handle_trigger(
    repository: &ClientRepository,
    webhook: &WebhookRow,
    payload: &WebhookBody,
) -> Result<Value, (StatusCode, String)> {
    let template_id = payload
        .template
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(id) = template_id {
        if template_by_id(id).is_none() {
            return Err(http_error(StatusCode::FORBIDDEN, "unknown template"));
        }
        if let Some(allowed) = parse_string_list(webhook.allowed_templates.as_deref()) {
            if !allowed.iter().any(|item| item == id) {
                return Err(http_error(StatusCode::FORBIDDEN, "template not allowed"));
            }
        }
    } else if parse_string_list(webhook.allowed_templates.as_deref()).is_some() {
        return Err(http_error(StatusCode::FORBIDDEN, "template not allowed"));
    }
    let template = template_id.and_then(template_by_id);
    let title = payload
        .title
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| template.as_ref().map(|item| item.title.clone()))
        .ok_or_else(|| http_error(StatusCode::BAD_REQUEST, "title is required"))?;
    if title.len() > 200 {
        return Err(http_error(StatusCode::BAD_REQUEST, "title is too long"));
    }
    let message = payload
        .message
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| template.as_ref().map(|item| item.message.clone()))
        .ok_or_else(|| http_error(StatusCode::BAD_REQUEST, "message is required"))?;
    if message.len() > 4000 {
        return Err(http_error(StatusCode::BAD_REQUEST, "message is too long"));
    }
    let severity = payload
        .severity
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| template.as_ref().map(|item| item.severity.clone()))
        .unwrap_or_else(|| "critical".to_string());
    if !ALLOWED_SEVERITIES.contains(&severity.as_str()) {
        return Err(http_error(StatusCode::BAD_REQUEST, "invalid severity"));
    }
    let (target_scope, client_ids) = parse_targets(webhook, payload.targets.as_ref())?;
    let priority = template
        .as_ref()
        .map(|item| item.priority)
        .unwrap_or(50)
        .min(webhook.max_priority)
        .clamp(0, 1000);
    let expires_at = match payload.expires_in_seconds {
        Some(seconds) if seconds > 0 && seconds <= 7 * 24 * 3600 => Some(
            (Utc::now() + chrono::Duration::seconds(seconds))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        ),
        Some(_) => {
            return Err(http_error(
                StatusCode::BAD_REQUEST,
                "invalid expires_in_seconds",
            ))
        }
        None => None,
    };
    let external_id = payload
        .external_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    if let Some(ref external_id) = external_id {
        if external_id.len() > 128 {
            return Err(http_error(StatusCode::BAD_REQUEST, "invalid external_id"));
        }
    }
    let created = create_alert_record(
        repository,
        CreateAlertSpec {
            title,
            message,
            severity,
            template,
            layout_id: None,
            target_scope,
            client_ids,
            display_index: None,
            expires_at,
            priority,
            source: SOURCE_WEBHOOK.to_string(),
            triggered_by: webhook.name.clone(),
            external_id,
            webhook_id: Some(webhook.id.clone()),
            cap_feed_id: None,
            target_value: webhook.default_target_value.clone(),
        },
    )
    .await?;
    Ok(alert_to_json(&created, &Utc::now().to_rfc3339()))
}

async fn handle_clear(
    repository: &ClientRepository,
    webhook: &WebhookRow,
    payload: &WebhookBody,
) -> Result<Value, (StatusCode, String)> {
    let alerts = load_alert_rows(repository).await.map_err(|_| internal())?;
    let alert = resolve_clear_target(&alerts, webhook, payload)?;
    if !webhook.allow_clear_any && alert.webhook_id.as_deref() != Some(webhook.id.as_str()) {
        return Err(http_error(
            StatusCode::FORBIDDEN,
            "webhook cannot clear this alert",
        ));
    }
    let cleared = clear_alert_record(repository, &alert.id, &webhook.name).await?;
    Ok(alert_to_json(&cleared, &Utc::now().to_rfc3339()))
}

fn resolve_clear_target<'a>(
    alerts: &'a [EmergencyAlertRow],
    webhook: &WebhookRow,
    payload: &WebhookBody,
) -> Result<&'a EmergencyAlertRow, (StatusCode, String)> {
    if let Some(alert_id) = payload
        .alert_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return alerts
            .iter()
            .find(|alert| alert.id == alert_id)
            .ok_or_else(|| http_error(StatusCode::NOT_FOUND, "alert not found"));
    }
    if let Some(external_id) = payload
        .external_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return alerts
            .iter()
            .find(|alert| {
                alert.external_id.as_deref() == Some(external_id)
                    && (webhook.allow_clear_any
                        || alert.webhook_id.as_deref() == Some(webhook.id.as_str()))
            })
            .ok_or_else(|| http_error(StatusCode::NOT_FOUND, "alert not found"));
    }
    Err(http_error(
        StatusCode::BAD_REQUEST,
        "alert_id or external_id is required",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emergency::{clear_alert, trigger_alert, TriggerAlertRequest};
    use crate::middleware::AuthenticatedPrincipal;
    use axum::extract::{Path, State};
    use axum::http::HeaderValue;
    use axum::Json;

    fn admin() -> AuthenticatedPrincipal {
        AuthenticatedPrincipal {
            username: "ada.admin".into(),
            role: "admin".into(),
        }
    }

    fn operator() -> AuthenticatedPrincipal {
        AuthenticatedPrincipal {
            username: "otto.op".into(),
            role: "operator".into(),
        }
    }

    fn signed_headers(secret: &str, body: &[u8], nonce: &str, timestamp: i64) -> HeaderMap {
        let ts = timestamp.to_string();
        let mut headers = HeaderMap::new();
        headers.insert(HEADER_TIMESTAMP, HeaderValue::from_str(&ts).unwrap());
        headers.insert(HEADER_NONCE, HeaderValue::from_str(nonce).unwrap());
        headers.insert(
            HEADER_SIGNATURE,
            HeaderValue::from_str(&sign_payload(secret, &ts, nonce, body)).unwrap(),
        );
        headers
    }

    async fn create_hook(repository: &ClientRepository, name: &str) -> (String, String) {
        let created = create_webhook(
            State(repository.clone()),
            Extension(admin()),
            Json(CreateWebhookRequest {
                name: name.into(),
                enabled: Some(true),
                allowed_templates: None,
                allowed_actions: None,
                allow_clear_any: Some(false),
                default_target_scope: Some("all".into()),
                default_target_value: None,
                max_priority: Some(100),
            }),
        )
        .await
        .expect("create webhook")
        .0;
        (
            created["id"].as_str().unwrap().to_string(),
            created["secret"].as_str().unwrap().to_string(),
        )
    }

    #[test]
    fn signature_accepts_valid_and_rejects_tampering() {
        let secret = "unit-test-secret";
        let body = br#"{"action":"trigger","template":"lockdown"}"#;
        let header = sign_payload(secret, "1700000000", "nonce-one", body);
        assert!(verify_signature(
            secret,
            "1700000000",
            "nonce-one",
            body,
            &header
        ));
        assert!(!verify_signature(
            "other-secret",
            "1700000000",
            "nonce-one",
            body,
            &header
        ));
        assert!(!verify_signature(
            secret,
            "1700000000",
            "nonce-one",
            br#"{"action":"clear"}"#,
            &header
        ));
        assert!(!verify_signature(
            secret,
            "1700000000",
            "nonce-one",
            body,
            "sha256=zzzz"
        ));
        assert!(!verify_signature(
            secret,
            "1700000000",
            "nonce-one",
            body,
            "md5=abcd"
        ));
    }

    #[test]
    fn timestamp_window_is_five_minutes() {
        assert!(timestamp_within_window("1000", 1000));
        assert!(timestamp_within_window("1000", 1299));
        assert!(!timestamp_within_window("1000", 1301));
        assert!(!timestamp_within_window("not-a-time", 1000));
    }

    #[tokio::test]
    async fn webhook_trigger_idempotency_replay_and_clear_permissions() {
        let repository = crate::test_db::repo().await;
        let (id, secret) = create_hook(&repository, "Lobby panel").await;
        let body = br#"{"action":"trigger","template":"lockdown","external_id":"panel-1"}"#;
        let now = Utc::now().timestamp();
        let first = ingest(
            &repository,
            &id,
            &signed_headers(&secret, body, "nonce-aaaa", now),
            body,
            "unknown",
        )
        .await
        .expect("trigger")
        .0;
        assert_eq!(first["source"], "webhook");
        assert_eq!(first["triggered_by"], "Lobby panel");
        let alert_id = first["id"].as_str().unwrap().to_string();

        let replay = ingest(
            &repository,
            &id,
            &signed_headers(&secret, body, "nonce-aaaa", now),
            body,
            "unknown",
        )
        .await
        .expect_err("replay");
        assert_eq!(replay.0, StatusCode::CONFLICT);

        let again = ingest(
            &repository,
            &id,
            &signed_headers(&secret, body, "nonce-bbbb", now),
            body,
            "unknown",
        )
        .await
        .expect("idempotent")
        .0;
        assert_eq!(again["id"], alert_id);

        let (other_id, other_secret) = create_hook(&repository, "Other panel").await;
        let clear_body = format!(r#"{{"action":"clear","alert_id":"{alert_id}"}}"#);
        let denied = ingest(
            &repository,
            &other_id,
            &signed_headers(&other_secret, clear_body.as_bytes(), "nonce-cccc", now),
            clear_body.as_bytes(),
            "unknown",
        )
        .await
        .expect_err("foreign clear");
        assert_eq!(denied.0, StatusCode::FORBIDDEN);

        let cleared = ingest(
            &repository,
            &id,
            &signed_headers(&secret, clear_body.as_bytes(), "nonce-dddd", now),
            clear_body.as_bytes(),
            "unknown",
        )
        .await
        .expect("own clear")
        .0;
        assert_eq!(cleared["id"], alert_id);
        assert!(cleared["cleared_at"].as_str().is_some());
    }

    #[tokio::test]
    async fn webhook_rejects_bad_auth_disabled_size_and_window() {
        let repository = crate::test_db::repo().await;
        let (id, secret) = create_hook(&repository, "Auth panel").await;
        let body = br#"{"action":"trigger","template":"evacuation"}"#;
        let now = Utc::now().timestamp();

        let bad_sig = ingest(
            &repository,
            &id,
            &signed_headers("wrong-secret", body, "nonce-eeee", now),
            body,
            "unknown",
        )
        .await
        .expect_err("wrong secret");
        assert_eq!(bad_sig.0, StatusCode::UNAUTHORIZED);
        assert!(!bad_sig.1.contains(&secret));

        let stale = ingest(
            &repository,
            &id,
            &signed_headers(&secret, body, "nonce-ffff", now - 400),
            body,
            "unknown",
        )
        .await
        .expect_err("stale");
        assert_eq!(stale.0, StatusCode::UNAUTHORIZED);

        let huge = vec![b'x'; MAX_BODY_BYTES + 1];
        let too_big = ingest(
            &repository,
            &id,
            &signed_headers(&secret, &huge, "nonce-gggg", now),
            &huge,
            "unknown",
        )
        .await
        .expect_err("too big");
        assert_eq!(too_big.0, StatusCode::PAYLOAD_TOO_LARGE);

        let _ = patch_webhook(
            State(repository.clone()),
            Extension(admin()),
            Path(id.clone()),
            Json(PatchWebhookRequest {
                name: None,
                enabled: Some(false),
                allowed_templates: None,
                allowed_actions: None,
                allow_clear_any: None,
                default_target_scope: None,
                default_target_value: None,
                max_priority: None,
            }),
        )
        .await
        .expect("disable");
        let disabled = ingest(
            &repository,
            &id,
            &signed_headers(&secret, body, "nonce-hhhh", now),
            body,
            "unknown",
        )
        .await
        .expect_err("disabled");
        assert_eq!(disabled.0, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn webhook_rate_limit_and_admin_role_and_secret_hygiene() {
        let repository = crate::test_db::repo().await;
        let forbidden = list_webhooks(State(repository.clone()), Extension(operator()))
            .await
            .expect_err("operator");
        assert_eq!(forbidden.0, StatusCode::FORBIDDEN);

        let (id, secret) = create_hook(&repository, "Rate panel").await;
        let listed = list_webhooks(State(repository.clone()), Extension(admin()))
            .await
            .expect("list")
            .0;
        let listed_text = listed.to_string();
        assert!(!listed_text.contains(&secret));
        assert!(!listed_text.contains("secret_ciphertext"));

        let body = br#"{"action":"trigger","template":"all_clear"}"#;
        let now = Utc::now().timestamp();
        for index in 0..10 {
            let nonce = format!("nonce-rate-{index:02}");
            let _ = ingest(
                &repository,
                &id,
                &signed_headers(&secret, body, &nonce, now),
                body,
                "rate-test-ip",
            )
            .await;
        }
        let limited = ingest(
            &repository,
            &id,
            &signed_headers(&secret, body, "nonce-rate-xx", now),
            body,
            "rate-test-ip",
        )
        .await
        .expect_err("rate");
        assert_eq!(limited.0, StatusCode::TOO_MANY_REQUESTS);

        let events = repository.list_audit_events(50).await.expect("audit");
        for event in events {
            let blob = format!(
                "{}{}{}",
                event.event_type,
                event.target.unwrap_or_default(),
                event.detail.unwrap_or_default()
            );
            assert!(!blob.contains(&secret), "secret leaked into audit");
        }

        let rotated = rotate_webhook(
            State(repository.clone()),
            Extension(admin()),
            Path(id.clone()),
        )
        .await
        .expect("rotate")
        .0;
        let new_secret = rotated["secret"].as_str().unwrap().to_string();
        assert_ne!(new_secret, secret);
        let listed = list_webhooks(State(repository.clone()), Extension(admin()))
            .await
            .expect("list after rotate")
            .0;
        assert!(!listed.to_string().contains(&new_secret));
        assert!(!listed.to_string().contains(&secret));
    }

    #[tokio::test]
    async fn webhook_respects_template_allow_list_and_manual_clear_still_works() {
        let repository = crate::test_db::repo().await;
        let created = create_webhook(
            State(repository.clone()),
            Extension(admin()),
            Json(CreateWebhookRequest {
                name: "Weather only".into(),
                enabled: Some(true),
                allowed_templates: Some(vec!["severe_weather".into()]),
                allowed_actions: Some(vec!["trigger".into()]),
                allow_clear_any: Some(false),
                default_target_scope: Some("all".into()),
                default_target_value: None,
                max_priority: Some(70),
            }),
        )
        .await
        .expect("create")
        .0;
        let id = created["id"].as_str().unwrap().to_string();
        let secret = created["secret"].as_str().unwrap().to_string();
        let now = Utc::now().timestamp();
        let denied_body = br#"{"action":"trigger","template":"lockdown"}"#;
        let denied = ingest(
            &repository,
            &id,
            &signed_headers(&secret, denied_body, "nonce-tmpl1", now),
            denied_body,
            "unknown",
        )
        .await
        .expect_err("template");
        assert_eq!(denied.0, StatusCode::FORBIDDEN);

        let manual = trigger_alert(
            State(repository.clone()),
            Extension(admin()),
            Json(TriggerAlertRequest {
                template: Some("lockdown".into()),
                title: None,
                message: None,
                severity: None,
                layout_id: None,
                target_scope: Some("all".into()),
                client_ids: vec![],
                target_value: None,
                display_index: None,
                expires_at: None,
                priority: None,
                source: None,
            }),
        )
        .await
        .expect("manual")
        .0;
        let _ = clear_alert(
            State(repository.clone()),
            Extension(admin()),
            Path(manual["id"].as_str().unwrap().to_string()),
        )
        .await
        .expect("manual clear");
    }
}
