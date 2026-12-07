//! E-sign forms add-on (phase 1).
//!
//! Native timesheet and requisition forms with calculated fields, a hyperlink
//! field type, PIN-confirmed signing (drawn or typed) on a kiosk or in the
//! admin UI, and a flattened, sealed PDF with an audit-trail page.
//!
//! Boundary: everything lives under `src/esign/`, the `/api/esign/*` routes,
//! the `esign_*` tables (`migrations/postgres/0010_esign.sql`) and the
//! `static/esign-kiosk.html` + `static/js/esign-*.js` UI. The host only provides a
//! storage handle (`ClientRepository` via `interactive_data::{q, x, tx}`),
//! admin authentication (middleware capabilities `esign_view`, `esign_sign`,
//! `esign_manage`, `esign_export`) and the interactive-data field validators.
//! Lifting the module into a standalone program means providing those three.
//!
//! Phase 2 (emailed signer links) adds a session origin `link:<id>` next to
//! `kiosk:<id>` and `admin:<user>`; phase 3 (uploaded PDFs) adds a template
//! kind with a page background. Neither changes the tables below.
//!
//! Step 2 (`gate`, `builder` and `layout`): the feature is the
//! `screentra.esign` add-on and is off unless enabled in System > Add-ons; a
//! visual form builder replaces hand-written JSON; and interactive layouts can
//! feed a form without opening it, as unsigned drafts that are signed later
//! (`esign_drafts`, `esign_layout_entries`, `0011_esign_drafts.sql`).

mod builder;
pub(crate) mod sandbox;
pub mod expr;
pub mod mail;
pub mod portal;
pub mod gate;
pub mod layout;
mod pdf;
pub mod pdfstore;
mod render;
pub mod seal;
pub mod template;
mod widths;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_p2;
#[cfg(test)]
mod dest_tests;

use crate::api::ClientRepository;
use crate::interactive_data::{q, tx, x, DStmt, DVal, FieldError, OpError, TxError};
use axum::{
    body::Bytes,
    extract::{connect_info::ConnectInfo, DefaultBodyLimit, FromRef, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use base64::Engine as _;
use chrono::{DateTime, Local, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use template::Definition;
use uuid::Uuid;

pub const ADDON_ID: &str = "screentra.esign";
pub const ADDON_VERSION: &str = "0.1.0";
pub const DEFAULT_KIOSK_IDLE_SECONDS: i64 = 60;
pub const ADMIN_SESSION_IDLE_SECONDS: i64 = 300;
pub const MAX_PIN_FAILURES: i64 = 5;
pub const LOCKOUT_SECONDS: i64 = 300;
/// Repeated lockouts escalate: each lockout within `LOCKOUT_ESCALATION_WINDOW_SECONDS` (since the last admin
/// unlock) doubles the next one, up to `MAX_LOCKOUT_SECONDS`.
pub const LOCKOUT_ESCALATION_WINDOW_SECONDS: i64 = 24 * 3600;
pub const MAX_LOCKOUT_SECONDS: i64 = 24 * 3600;

/// Lockout length after `prior_lockouts` earlier lockouts in the escalation window: 5 min, 10, 20, ... capped at 24 h.
pub fn lockout_seconds(prior_lockouts: u32) -> i64 {
    LOCKOUT_SECONDS.saturating_mul(1i64 << prior_lockouts.min(20)).min(MAX_LOCKOUT_SECONDS)
}

/// Earlier lockouts of this signer in the escalation window that came after the last admin unlock. Read from the
/// audit log, so no schema change is needed.
async fn recent_lockouts(repo: &ClientRepository, signer_id: &str) -> u32 {
    let cutoff = Utc::now() - chrono::Duration::seconds(LOCKOUT_ESCALATION_WINDOW_SECONDS);
    let rows = match q(
        repo,
        "SELECT at, action, detail_json FROM esign_audit WHERE signer_id = ?1 AND action IN ('identify_lockout', 'signer_updated') ORDER BY at DESC LIMIT 200",
        &[DVal::t(signer_id)],
    )
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            log::warn!("esign lockout history read failed: {e:?}");
            return 0;
        }
    };
    let mut count = 0u32;
    for r in &rows {
        let Some(at) = r[0].text().as_deref().and_then(parse_time) else { continue };
        if at < cutoff { break; }
        match r[1].s().as_str() {
            "identify_lockout" => count += 1,
            _ => {
                let unlocked = r[2].text().and_then(|d| serde_json::from_str::<Value>(&d).ok())
                    .and_then(|d| d.get("changed").and_then(Value::as_array).map(|c| c.iter().any(|v| v == "unlock" || v == "pin")))
                    .unwrap_or(false);
                if unlocked { break; }
            }
        }
    }
    count
}
const IDENTIFY_PER_MINUTE: usize = 12;
const MAX_SIGN_BODY: usize = 512 * 1024;
const MAX_VERIFY_BODY: usize = 20 * 1024 * 1024;
const MAX_STROKES: usize = 300;
const MAX_POINTS: usize = 8000;

/// Third-party code the add-on relies on (all already in the server's tree,
/// all permissive). Shown by `/api/esign/status` and in docs/esign.
pub const LIBRARIES: &[(&str, &str, &str)] = &[
    ("ring", "Ed25519 seal signatures, random tokens", "Apache-2.0 AND ISC"),
    ("sha2", "SHA-256 content and file hashes", "MIT OR Apache-2.0"),
    ("argon2", "PIN hashing (argon2id)", "MIT OR Apache-2.0"),
    ("base64", "encoding of keys, signatures and stored PDFs", "MIT OR Apache-2.0"),
    ("url", "hyperlink validation", "MIT OR Apache-2.0"),
    ("chrono", "dates and times", "MIT OR Apache-2.0"),
    ("serde_json", "template and record JSON", "MIT OR Apache-2.0"),
    ("Helvetica AFM metrics", "text widths for PDF layout (data only)", "Adobe Core14 AFM, freely redistributable"),
];

// ── Schema ──────────────────────────────────────────────────────────────────

const SCHEMA_SQL: &str = include_str!("../../migrations/postgres/0010_esign.sql");
const DRAFTS_SQL: &str = include_str!("../../migrations/postgres/0011_esign_drafts.sql");
const TEMPLATE_DRAFTS_SQL: &str = include_str!("../../migrations/postgres/0012_esign_template_drafts.sql");
const PHASE2_SQL: &str = include_str!("../../migrations/postgres/0013_esign_phase2.sql");

pub const POSTGRES_MIGRATION: &str = SCHEMA_SQL;
pub const POSTGRES_MIGRATION_DRAFTS: &str = DRAFTS_SQL;
pub const POSTGRES_MIGRATION_TEMPLATE_DRAFTS: &str = TEMPLATE_DRAFTS_SQL;
pub const POSTGRES_MIGRATION_PHASE2: &str = PHASE2_SQL;

// ── Small helpers ───────────────────────────────────────────────────────────

fn now() -> String { Utc::now().to_rfc3339() }
fn st(sql: &str, params: Vec<DVal>) -> DStmt { DStmt { sql: sql.into(), params, expect_rows: false } }
fn st_expect(sql: &str, params: Vec<DVal>) -> DStmt { DStmt { sql: sql.into(), params, expect_rows: true } }

fn audit_stmt(actor: &str, action: &str, document: Option<&str>, signer: Option<&str>, origin: Option<&str>, ip: Option<&str>, detail: &Value) -> DStmt {
    st(
        "INSERT INTO esign_audit (id, at, actor, action, document_id, signer_id, origin, client_ip, detail_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        vec![DVal::t(Uuid::new_v4().to_string()), DVal::t(now()), DVal::t(actor), DVal::t(action), DVal::ot(document), DVal::ot(signer), DVal::ot(origin), DVal::ot(ip), DVal::t(detail.to_string())],
    )
}

async fn audit(repo: &ClientRepository, actor: &str, action: &str, document: Option<&str>, signer: Option<&str>, origin: Option<&str>, ip: Option<&str>, detail: Value) {
    if let Err(e) = tx(repo, &[audit_stmt(actor, action, document, signer, origin, ip, &detail)]).await {
        log::warn!("esign audit write failed: {e:?}");
    }
}

fn tx_err(e: TxError, what: &str) -> OpError {
    match e {
        TxError::Expectation(_) => OpError::Conflict(format!("{what} changed meanwhile; reload and try again")),
        TxError::Other(m) => OpError::Internal(m),
    }
}

fn unprocessable(message: &str, errors: &[FieldError], mismatches: &[FieldError]) -> Response {
    (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": message, "errors": errors, "mismatches": mismatches}))).into_response()
}

fn deny(code: StatusCode, message: &str) -> Response {
    (code, Json(json!({"error": message}))).into_response()
}

fn random_token() -> String {
    use ring::rand::SecureRandom;
    let mut buf = [0u8; 32];
    ring::rand::SystemRandom::new().fill(&mut buf).expect("system random");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}

fn token_hash(token: &str) -> String { seal::sha256_hex(format!("screentra-esign-token|{token}").as_bytes()) }

/// Card UIDs from a keyboard-wedge reader are normalised (hex digits only,
/// upper case) and stored hashed.
pub fn normalize_card_uid(raw: &str) -> Option<String> {
    let s: String = raw.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_uppercase();
    if (4..=40).contains(&s.len()) { Some(s) } else { None }
}
pub fn card_hash(uid: &str) -> String { seal::sha256_hex(format!("screentra-esign-card|{uid}").as_bytes()) }

fn clean_text(raw: &str, max: usize, what: &str) -> Result<String, OpError> {
    let s = raw.trim();
    if s.is_empty() { return Err(OpError::Invalid(format!("{what} is required"))); }
    if s.chars().count() > max || s.chars().any(char::is_control) { return Err(OpError::Invalid(format!("{what} must be at most {max} characters with no control characters"))); }
    Ok(s.to_string())
}

pub fn clean_code(raw: &str) -> Result<String, OpError> {
    let s = raw.trim().to_ascii_uppercase();
    if s.is_empty() || s.len() > 20 || !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(OpError::Invalid("Employee code must be 1 to 20 letters, digits or dashes".into()));
    }
    Ok(s)
}

pub fn clean_pin(raw: &str) -> Result<String, OpError> {
    if !(4..=8).contains(&raw.len()) || !raw.chars().all(|c| c.is_ascii_digit()) {
        return Err(OpError::Invalid("PIN must be 4 to 8 digits".into()));
    }
    if raw.chars().all(|c| Some(c) == raw.chars().next()) || "0123456789".contains(raw) || "9876543210".contains(raw) {
        return Err(OpError::Invalid("PIN is too easy to guess (no repeated or sequential digits)".into()));
    }
    Ok(raw.to_string())
}

fn client_ip(headers: &HeaderMap, conn: Option<&ConnectInfo<std::net::SocketAddr>>) -> String {
    crate::auth::client_ip(headers, conn.map(|c| c.0.ip()))
}

fn user_agent(headers: &HeaderMap) -> String {
    headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").chars().filter(|c| !c.is_control()).take(300).collect()
}

fn parse_time(s: &str) -> Option<DateTime<Utc>> { DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&Utc)) }

fn display_time(t: &DateTime<Utc>) -> String {
    let local = t.with_timezone(&Local);
    format!("{} (UTC {})", local.format("%Y-%m-%d %H:%M:%S %:z"), t.format("%Y-%m-%d %H:%M:%SZ"))
}

fn display_time_short(t: &DateTime<Utc>) -> String {
    t.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S %:z").to_string()
}

// ── Rate limit for identify attempts ────────────────────────────────────────

fn identify_limiter() -> &'static Mutex<HashMap<String, Vec<std::time::Instant>>> {
    static L: OnceLock<Mutex<HashMap<String, Vec<std::time::Instant>>>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(HashMap::new()))
}

fn identify_allowed(key: &str) -> bool {
    let mut map = identify_limiter().lock().unwrap_or_else(|e| e.into_inner());
    let cutoff = std::time::Instant::now() - std::time::Duration::from_secs(60);
    if map.len() > 10_000 { map.clear(); }
    let entry = map.entry(key.to_string()).or_default();
    entry.retain(|t| *t > cutoff);
    if entry.len() >= IDENTIFY_PER_MINUTE { return false; }
    entry.push(std::time::Instant::now());
    true
}

// ── Seal key ────────────────────────────────────────────────────────────────

fn key_cache() -> &'static Mutex<Option<Arc<seal::SealKey>>> {
    static K: OnceLock<Mutex<Option<Arc<seal::SealKey>>>> = OnceLock::new();
    K.get_or_init(|| Mutex::new(None))
}

async fn seal_key(repo: &ClientRepository) -> Result<Arc<seal::SealKey>, OpError> {
    let cached = key_cache().lock().unwrap_or_else(|e| e.into_inner()).clone();
    let key = match cached {
        Some(k) => k,
        None => {
            let k = Arc::new(seal::load_or_create(&seal::key_path()).map_err(OpError::Internal)?);
            *key_cache().lock().unwrap_or_else(|e| e.into_inner()) = Some(k.clone());
            k
        }
    };
    let known = q(repo, "SELECT COUNT(*) FROM esign_keys WHERE fingerprint = ?1", &[DVal::t(&key.fingerprint)]).await?;
    if known.first().and_then(|r| r[0].int()).unwrap_or(0) == 0 {
        x(repo, "INSERT INTO esign_keys (fingerprint, alg, public_b64, created_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (fingerprint) DO NOTHING", &[DVal::t(&key.fingerprint), DVal::t(seal::SEAL_ALG), DVal::t(&key.public_b64), DVal::t(now())]).await?;
    }
    Ok(key)
}

// ── Templates ───────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct TemplateRow { pub id: String, pub slug: String, pub kind: String, pub name: String, pub version: i64, pub def: Definition, pub builtin: bool, pub archived: bool }

const TEMPLATE_COLS: &str = "id, slug, kind, name, version, definition_json, builtin, archived_at";

fn template_from(r: &[DVal]) -> Option<TemplateRow> {
    Some(TemplateRow {
        id: r[0].s(), slug: r[1].s(), kind: r[2].s(), name: r[3].s(), version: r[4].int().unwrap_or(1),
        def: serde_json::from_str(&r[5].s()).ok()?, builtin: r[6].int().unwrap_or(0) == 1, archived: r[7].text().is_some(),
    })
}

fn template_json(t: &TemplateRow) -> Value {
    json!({"id": t.id, "slug": t.slug, "kind": t.kind, "name": t.name, "version": t.version, "builtin": t.builtin, "archived": t.archived, "definition": t.def})
}

/// Install the built-in templates once (idempotent on slug).
pub async fn ensure_templates(repo: &ClientRepository) -> Result<(), OpError> {
    for (slug, def) in template::builtin() {
        let exists = q(repo, "SELECT COUNT(*) FROM esign_templates WHERE slug = ?1", &[DVal::t(&slug)]).await?;
        if exists.first().and_then(|r| r[0].int()).unwrap_or(0) > 0 { continue; }
        let id = Uuid::new_v4().to_string();
        let body = serde_json::to_string(&def).map_err(|e| OpError::Internal(e.to_string()))?;
        let ts = now();
        let r = tx(repo, &[
            st("INSERT INTO esign_templates (id, slug, kind, name, version, definition_json, builtin, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, 1, ?5, 1, ?6, ?6)", vec![DVal::t(&id), DVal::t(&slug), DVal::t(&def.kind), DVal::t(&def.name), DVal::t(&body), DVal::t(&ts)]),
            st("INSERT INTO esign_template_versions (template_id, version, definition_json, created_at, created_by) VALUES (?1, 1, ?2, ?3, 'system')", vec![DVal::t(&id), DVal::t(&body), DVal::t(&ts)]),
        ]).await;
        if let Err(e) = r {
            // A concurrent request may have installed it; only fail if it is still missing.
            let again = q(repo, "SELECT COUNT(*) FROM esign_templates WHERE slug = ?1", &[DVal::t(&slug)]).await?;
            if again.first().and_then(|r| r[0].int()).unwrap_or(0) == 0 { return Err(tx_err(e, "Template")); }
        }
    }
    Ok(())
}

pub async fn load_template(repo: &ClientRepository, id: &str) -> Result<Option<TemplateRow>, OpError> {
    let rows = q(repo, &format!("SELECT {TEMPLATE_COLS} FROM esign_templates WHERE id = ?1 OR slug = ?1"), &[DVal::t(id)]).await?;
    Ok(rows.first().and_then(|r| template_from(r)))
}

async fn template_version(repo: &ClientRepository, id: &str, version: i64) -> Result<Option<Definition>, OpError> {
    let rows = q(repo, "SELECT definition_json FROM esign_template_versions WHERE template_id = ?1 AND version = ?2", &[DVal::t(id), DVal::i(version)]).await?;
    Ok(rows.first().and_then(|r| serde_json::from_str(&r[0].s()).ok()))
}

async fn list_templates(repo: &ClientRepository, include_archived: bool) -> Result<Vec<TemplateRow>, OpError> {
    ensure_templates(repo).await?;
    let rows = q(repo, &format!("SELECT {TEMPLATE_COLS} FROM esign_templates ORDER BY builtin DESC, name LIMIT 200"), &[]).await?;
    Ok(rows.iter().filter_map(|r| template_from(r)).filter(|t| include_archived || !t.archived).collect())
}

// ── Signers and sessions ────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct SignerRow { pub id: String, pub code: String, pub name: String, pub email: Option<String>, pub pin_hash: Option<String>, pub has_card: bool, pub active: bool, pub failed: i64, pub locked_until: Option<String>, pub groups: Vec<String>, pub external: bool }

impl SignerRow {
    /// May this person sign a form whose signer role is limited to `groups`?
    pub fn may_sign(&self, groups: &[String]) -> bool {
        groups.is_empty() || self.groups.iter().any(|g| groups.iter().any(|w| w.eq_ignore_ascii_case(g)))
    }
}

impl SignerRow {
    /// May this person sign this form? The form can name groups and/or people (by code); empty means anyone active.
    pub fn may_sign_def(&self, def: &Definition) -> bool {
        let people = def.signer_people();
        let groups = def.signer_groups();
        if groups.is_empty() && people.is_empty() { return true; }
        if self.external { return false; }
        people.iter().any(|c| c.eq_ignore_ascii_case(&self.code)) || self.may_sign(&groups) && !groups.is_empty()
    }

    /// May this person sign as `role`? A role with no groups, people or email is open to any active staff member.
    /// People outside the organization only sign through an emailed link addressed to them.
    pub fn may_sign_role(&self, def: &Definition, role: &str) -> bool {
        let people = def.role_people(role);
        let groups = def.role_groups(role);
        let email = def.role_email(role);
        if let (Some(want), Some(have)) = (&email, &self.email) {
            if want.eq_ignore_ascii_case(have) { return true; }
        }
        if self.external { return false; }
        if groups.is_empty() && people.is_empty() { return email.is_none(); }
        people.iter().any(|c| c.eq_ignore_ascii_case(&self.code)) || !groups.is_empty() && self.may_sign(&groups)
    }
}

const SIGNER_COLS: &str = "id, code, display_name, email, pin_hash, card_hash, active, failed_attempts, locked_until, groups_json, kind";

/// System signer for anonymous layout entries (a requisition request from a
/// lobby screen). It cannot sign in: it is inactive and has no PIN.
pub const ANONYMOUS_SIGNER_ID: &str = "esign-anonymous";

fn signer_from(r: &[DVal]) -> SignerRow {
    SignerRow { id: r[0].s(), code: r[1].s(), name: r[2].s(), email: r[3].text(), pin_hash: r[4].text(), has_card: r[5].text().is_some(), active: r[6].int().unwrap_or(0) == 1, failed: r[7].int().unwrap_or(0), locked_until: r[8].text(), groups: r[9].text().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(), external: r.get(10).and_then(DVal::text).as_deref() == Some("external") }
}

fn signer_json(s: &SignerRow) -> Value {
    let locked = s.locked_until.as_deref().and_then(parse_time).filter(|t| *t > Utc::now()).map(|t| t.to_rfc3339());
    json!({"id": s.id, "code": s.code, "name": s.name, "email": s.email, "has_pin": s.pin_hash.is_some(), "has_card": s.has_card, "active": s.active, "locked_until": locked, "groups": s.groups, "external": s.external})
}

async fn load_signer(repo: &ClientRepository, id: &str) -> Result<Option<SignerRow>, OpError> {
    let rows = q(repo, &format!("SELECT {SIGNER_COLS} FROM esign_signers WHERE id = ?1"), &[DVal::t(id)]).await?;
    Ok(rows.first().map(|r| signer_from(r)))
}

/// How a person says who they are. Phase 1 tests `Code`; `Card` is the slot
/// for a USB NFC reader in keyboard-wedge mode (it types the UID followed by
/// Enter). Either way the PIN is still required before signing.
#[derive(Clone, Debug, PartialEq)]
pub enum Identifier { Code(String), Card(String) }

impl Identifier {
    pub fn method(&self) -> &'static str { match self { Identifier::Code(_) => "code+pin", Identifier::Card(_) => "card+pin" } }
}

fn dummy_hash() -> &'static str {
    static H: OnceLock<String> = OnceLock::new();
    H.get_or_init(|| crate::auth::hash_password("screentra-esign-dummy-pin"))
}

pub struct SessionInfo { pub token: String, pub signer: SignerRow, pub idle_seconds: i64, pub method: String }

/// Check an identifier and PIN, with per-signer lockout, without opening a
/// session. Errors are (status, message) so callers can shape them.
pub async fn verify_identity(repo: &ClientRepository, who: &Identifier, pin: &str, origin: &str, ip: &str) -> Result<SignerRow, (StatusCode, String)> {
    let internal = |e: String| (StatusCode::INTERNAL_SERVER_ERROR, e);
    let (sql_where, value) = match who {
        Identifier::Code(c) => ("code = ?1", clean_code(c).map_err(|_| (StatusCode::BAD_REQUEST, "Enter your employee code".to_string()))?),
        Identifier::Card(uid) => ("card_hash = ?1", card_hash(&normalize_card_uid(uid).ok_or((StatusCode::BAD_REQUEST, "Card not recognised".to_string()))?)),
    };
    let rows = q(repo, &format!("SELECT {SIGNER_COLS} FROM esign_signers WHERE {sql_where}"), &[DVal::t(&value)]).await.map_err(internal)?;
    let signer = rows.first().map(|r| signer_from(r));
    let generic = "Employee code or PIN is not right".to_string();
    let Some(signer) = signer.filter(|s| s.active) else {
        let _ = crate::auth::verify_password_off_thread(pin, dummy_hash()).await;
        audit(repo, origin, "identify_failed", None, None, Some(origin), Some(ip), json!({"method": who.method(), "reason": "unknown"})).await;
        return Err((StatusCode::UNAUTHORIZED, generic));
    };
    if let Some(until) = signer.locked_until.as_deref().and_then(parse_time) {
        if until > Utc::now() {
            audit(repo, origin, "identify_locked", None, Some(&signer.id), Some(origin), Some(ip), json!({"method": who.method()})).await;
            return Err((StatusCode::TOO_MANY_REQUESTS, "Too many wrong PINs. Try again later or ask an administrator.".into()));
        }
    }
    let ok = match signer.pin_hash.as_deref() {
        Some(h) => crate::auth::verify_password_off_thread(pin, h).await,
        None => { let _ = crate::auth::verify_password_off_thread(pin, dummy_hash()).await; false }
    };
    if !ok {
        let failed = signer.failed + 1;
        let (failed, locked, lock_seconds) = if failed >= MAX_PIN_FAILURES {
            let seconds = lockout_seconds(recent_lockouts(repo, &signer.id).await);
            (0, Some((Utc::now() + chrono::Duration::seconds(seconds)).to_rfc3339()), Some(seconds))
        } else {
            (failed, None, None)
        };
        let _ = x(repo, "UPDATE esign_signers SET failed_attempts = ?1, locked_until = ?2 WHERE id = ?3", &[DVal::i(failed), DVal::ot(locked.as_deref()), DVal::t(&signer.id)]).await;
        let mut detail = json!({"method": who.method(), "reason": "pin"});
        if let Some(seconds) = lock_seconds { detail["lockout_seconds"] = json!(seconds); }
        audit(repo, origin, if locked.is_some() { "identify_lockout" } else { "identify_failed" }, None, Some(&signer.id), Some(origin), Some(ip), detail).await;
        return Err((StatusCode::UNAUTHORIZED, generic));
    }
    if signer.failed > 0 {
        let _ = x(repo, "UPDATE esign_signers SET failed_attempts = 0, locked_until = NULL WHERE id = ?1", &[DVal::t(&signer.id)]).await;
    }
    Ok(signer)
}

/// Verify identity and PIN, with per-signer lockout. Returns a new session.
pub async fn identify(repo: &ClientRepository, who: Identifier, pin: &str, origin: &str, idle_seconds: i64, ip: &str) -> Result<SessionInfo, Response> {
    let signer = verify_identity(repo, &who, pin, origin, ip).await.map_err(|(code, m)| deny(code, &m))?;
    let token = random_token();
    let ts = now();
    let r = tx(repo, &[
        st("UPDATE esign_signers SET failed_attempts = 0, locked_until = NULL WHERE id = ?1", vec![DVal::t(&signer.id)]),
        // One live session per origin: a new sign-in ends the previous one.
        st("UPDATE esign_sessions SET ended_at = ?1 WHERE origin = ?2 AND ended_at IS NULL", vec![DVal::t(&ts), DVal::t(origin)]),
        st("INSERT INTO esign_sessions (token_hash, signer_id, origin, method, created_at, last_seen_at, idle_seconds) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)", vec![DVal::t(token_hash(&token)), DVal::t(&signer.id), DVal::t(origin), DVal::t(who.method()), DVal::t(&ts), DVal::i(idle_seconds)]),
        audit_stmt(origin, "identified", None, Some(&signer.id), Some(origin), Some(ip), &json!({"method": who.method()})),
    ]).await;
    r.map_err(|e| tx_err(e, "Session").into_response())?;
    Ok(SessionInfo { token, signer, idle_seconds, method: who.method().to_string() })
}

/// Resolve a live session for `origin`, enforcing the idle timeout server-side.
pub async fn session(repo: &ClientRepository, headers: &HeaderMap, origin: &str) -> Result<SessionInfo, Response> {
    let token = headers.get("x-esign-session").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if token.is_empty() || token.len() > 100 {
        return Err(deny(StatusCode::UNAUTHORIZED, "Sign in first"));
    }
    let rows = q(repo, "SELECT signer_id, origin, last_seen_at, idle_seconds, method FROM esign_sessions WHERE token_hash = ?1 AND ended_at IS NULL", &[DVal::t(token_hash(&token))]).await.map_err(|e| OpError::Internal(e).into_response())?;
    let Some(r) = rows.first() else { return Err(deny(StatusCode::UNAUTHORIZED, "Signed out. Sign in again.")) };
    if r[1].s() != origin {
        return Err(deny(StatusCode::UNAUTHORIZED, "Signed out. Sign in again."));
    }
    let idle = r[3].int().unwrap_or(DEFAULT_KIOSK_IDLE_SECONDS);
    let last = parse_time(&r[2].s()).unwrap_or_else(Utc::now);
    // A few seconds of grace for the round trip.
    if Utc::now() > last + chrono::Duration::seconds(idle + 5) {
        let _ = x(repo, "UPDATE esign_sessions SET ended_at = ?1 WHERE token_hash = ?2", &[DVal::t(now()), DVal::t(token_hash(&token))]).await;
        audit(repo, origin, "signed_out_idle", None, Some(&r[0].s()), Some(origin), None, json!({})).await;
        return Err(deny(StatusCode::UNAUTHORIZED, "Signed out after inactivity. Sign in again."));
    }
    let signer = load_signer(repo, &r[0].s()).await.map_err(|e| e.into_response())?.filter(|s| s.active).ok_or_else(|| deny(StatusCode::UNAUTHORIZED, "Signer is no longer active"))?;
    let _ = x(repo, "UPDATE esign_sessions SET last_seen_at = ?1 WHERE token_hash = ?2", &[DVal::t(now()), DVal::t(token_hash(&token))]).await;
    Ok(SessionInfo { token, signer, idle_seconds: idle, method: r[4].s() })
}

async fn end_session(repo: &ClientRepository, headers: &HeaderMap, origin: &str) -> Result<(), OpError> {
    let token = headers.get("x-esign-session").and_then(|v| v.to_str().ok()).unwrap_or("");
    if token.is_empty() { return Ok(()); }
    let rows = q(repo, "SELECT signer_id FROM esign_sessions WHERE token_hash = ?1 AND origin = ?2 AND ended_at IS NULL", &[DVal::t(token_hash(token)), DVal::t(origin)]).await?;
    if let Some(r) = rows.first() {
        tx(repo, &[
            st("UPDATE esign_sessions SET ended_at = ?1 WHERE token_hash = ?2", vec![DVal::t(now()), DVal::t(token_hash(token))]),
            audit_stmt(origin, "signed_out", None, Some(&r[0].s()), Some(origin), None, &json!({})),
        ]).await.map_err(|e| tx_err(e, "Session"))?;
    }
    Ok(())
}

// ── Kiosks ──────────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct KioskRow { pub id: String, pub name: String, pub idle_seconds: i64, pub template_ids: Option<Vec<String>>, pub revoked: bool, pub created_at: String }

impl KioskRow {
    pub fn offers(&self, t: &TemplateRow) -> bool {
        self.template_ids.as_ref().map(|ids| ids.contains(&t.id) || ids.contains(&t.slug)).unwrap_or(true)
    }
}

async fn kiosk_from_headers(repo: &ClientRepository, headers: &HeaderMap) -> Result<KioskRow, Response> {
    let token = headers.get("x-esign-kiosk").and_then(|v| v.to_str().ok()).unwrap_or("");
    if token.is_empty() || token.len() > 100 {
        return Err(deny(StatusCode::UNAUTHORIZED, "This kiosk link is missing its key. Open the kiosk link from E-Signatures > Kiosks."));
    }
    let rows = q(repo, "SELECT id, name, idle_seconds, template_ids_json, revoked_at, created_at FROM esign_kiosks WHERE token_hash = ?1", &[DVal::t(token_hash(token))]).await.map_err(|e| OpError::Internal(e).into_response())?;
    let k = rows.first().map(|r| KioskRow { id: r[0].s(), name: r[1].s(), idle_seconds: r[2].int().unwrap_or(DEFAULT_KIOSK_IDLE_SECONDS), template_ids: r[3].text().and_then(|s| serde_json::from_str(&s).ok()), revoked: r[4].text().is_some(), created_at: r[5].s() });
    match k {
        Some(k) if !k.revoked => Ok(k),
        _ => Err(deny(StatusCode::UNAUTHORIZED, "This kiosk link is not valid any more.")),
    }
}

// ── Signing ─────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, Default)]
pub struct SignPayload {
    #[serde(default)]
    pub template_id: Option<String>,
    #[serde(default)]
    pub values: Value,
    #[serde(default)]
    pub signature: Value,
    #[serde(default)]
    pub consent: bool,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    /// Sign this unsigned draft (filled from an interactive layout).
    #[serde(default)]
    pub draft_id: Option<String>,
    /// The draft version the signer saw; signing fails with 409 if rows arrived since.
    #[serde(default)]
    pub draft_version: Option<i64>,
    /// Server-side only: seal without a signature (layout binding marked
    /// "no signature required"); the text says how the person was identified.
    #[serde(skip)]
    pub unsigned: Option<String>,
    /// Server-side only: use this template version instead of the current one.
    #[serde(skip)]
    pub pinned_version: Option<i64>,
    /// Server-side only: where the data came from (layout, display, entry ids).
    #[serde(skip)]
    pub source: Option<Value>,
    /// Multi-role forms: the role this person signs as (e.g. "supervisor").
    /// Missing means the first role.
    #[serde(default)]
    pub role: Option<String>,
    /// Server-side only: an emailed link addressed to this person already
    /// authorised them for `role` on this document.
    #[serde(skip)]
    pub role_authorized: bool,
}

/// Check and normalise a drawn or typed signature.
pub fn clean_signature(sig: &Value, signer_name: &str) -> Result<Value, String> {
    match sig.get("type").and_then(Value::as_str) {
        Some("typed") => {
            let text = sig.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if text.chars().count() < 2 || text.chars().count() > 80 || text.chars().any(char::is_control) {
                return Err("Type your full name to sign (2 to 80 characters)".into());
            }
            let _ = signer_name;
            Ok(json!({"type": "typed", "text": text}))
        }
        Some("drawn") => {
            let w = sig.get("width").and_then(Value::as_f64).filter(|v| (50.0..=4000.0).contains(v)).ok_or("Signature pad size is missing")?;
            let h = sig.get("height").and_then(Value::as_f64).filter(|v| (30.0..=4000.0).contains(v)).ok_or("Signature pad size is missing")?;
            let strokes = sig.get("strokes").and_then(Value::as_array).ok_or("Draw your signature")?;
            if strokes.is_empty() || strokes.len() > MAX_STROKES { return Err("Draw your signature".into()); }
            let mut total = 0usize;
            let mut out = Vec::new();
            let (mut minx, mut maxx, mut miny, mut maxy) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
            for s in strokes {
                let pts = s.as_array().ok_or("Bad signature data")?;
                let mut clean = Vec::new();
                for p in pts {
                    let a = p.as_array().ok_or("Bad signature data")?;
                    let (px, py) = (a.first().and_then(Value::as_f64).ok_or("Bad signature data")?, a.get(1).and_then(Value::as_f64).ok_or("Bad signature data")?);
                    if !px.is_finite() || !py.is_finite() { return Err("Bad signature data".into()); }
                    let (px, py) = (px.clamp(0.0, w), py.clamp(0.0, h));
                    minx = minx.min(px); maxx = maxx.max(px); miny = miny.min(py); maxy = maxy.max(py);
                    clean.push(json!([expr::round_to(px, 1), expr::round_to(py, 1)]));
                }
                total += clean.len();
                if total > MAX_POINTS { return Err("Signature has too many points; clear it and sign again".into()); }
                if !clean.is_empty() { out.push(Value::Array(clean)); }
            }
            if total < 8 || (maxx - minx) < 20.0 && (maxy - miny) < 20.0 {
                return Err("The signature is too small; sign across the pad".into());
            }
            Ok(json!({"type": "drawn", "width": w, "height": h, "strokes": out}))
        }
        _ => Err("Choose to draw or type your signature".into()),
    }
}

pub struct SignContext<'a> { pub origin: &'a str, pub actor: &'a str, pub ip: &'a str, pub user_agent: &'a str, pub kiosk_name: Option<&'a str> }

fn summary_values(def: &Definition, data: &Value) -> (Option<String>, Option<String>) {
    let get = |k: &Option<String>| k.as_ref().and_then(|k| data.pointer(&format!("/fields/{k}"))).filter(|v| !v.is_null()).map(|v| template::display(v, None));
    (get(&def.summary.period), get(&def.summary.amount))
}

fn default_title(def: &Definition, data: &Value, signer: &SignerRow) -> String {
    let (period, _) = summary_values(def, data);
    match period { Some(p) => format!("{} – {} – {p}", def.name, signer.name), None => format!("{} – {}", def.name, signer.name) }
}

/// Create a new document (revision 1) or a new revision of `existing`.
pub async fn sign(repo: &ClientRepository, ctx: &SignContext<'_>, signer: &SignerRow, identity_method: &str, p: &SignPayload, existing: Option<&str>) -> Result<Value, Response> {
    let signature = match &p.unsigned {
        Some(identity) => json!({"type": "none", "identity": identity}),
        None => {
            if !p.consent {
                return Err(deny(StatusCode::BAD_REQUEST, "Tick the consent box to sign electronically"));
            }
            clean_signature(&p.signature, &signer.name).map_err(|e| deny(StatusCode::BAD_REQUEST, &e))?
        }
    };
    let draft = match (&p.draft_id, existing) {
        (Some(id), None) => Some(layout::load_draft(repo, id).await.map_err(|e| e.into_response())?.ok_or_else(|| deny(StatusCode::NOT_FOUND, "Draft not found"))?),
        (Some(_), Some(_)) => return Err(deny(StatusCode::BAD_REQUEST, "A correction cannot also sign a draft")),
        _ => None,
    };
    if let Some(d) = &draft {
        if d.status != "open" { return Err(deny(StatusCode::CONFLICT, "This draft was already signed or discarded")); }
        if p.draft_version.map(|v| v != d.version).unwrap_or(false) { return Err(deny(StatusCode::CONFLICT, "New entries arrived for this draft; reload it before signing")); }
        if d.signer_id != signer.id && d.signer_id != ANONYMOUS_SIGNER_ID {
            return Err(deny(StatusCode::FORBIDDEN, "Only the person this draft belongs to can sign it"));
        }
        if p.template_id.as_deref().map(|t| t != d.template_id).unwrap_or(false) {
            return Err(deny(StatusCode::BAD_REQUEST, "The draft belongs to another form"));
        }
    }
    // Template: new documents use the template's current version; revisions keep the document's pinned version.
    let (doc_id, revision, tpl, tpl_version, def, previous, title_prev) = match existing {
        None => {
            let tid = draft.as_ref().map(|d| d.template_id.as_str()).or(p.template_id.as_deref()).unwrap_or("");
            let t = load_template(repo, tid).await.map_err(|e| e.into_response())?.filter(|t| !t.archived || draft.is_some()).ok_or_else(|| deny(StatusCode::NOT_FOUND, "Form not found"))?;
            // A draft stays on the form version it was started with.
            let pinned = draft.as_ref().map(|d| d.template_version).or(p.pinned_version).filter(|v| *v != t.version);
            let (ver, def) = match pinned {
                Some(v) => (v, template_version(repo, &t.id, v).await.map_err(|e| e.into_response())?.ok_or_else(|| deny(StatusCode::CONFLICT, "That form version is missing"))?),
                None => (t.version, t.def.clone()),
            };
            (Uuid::new_v4().to_string(), 1i64, t.clone(), ver, def, None, None)
        }
        Some(id) => {
            let rows = q(repo, "SELECT template_id, signer_id, current_revision, title FROM esign_documents WHERE id = ?1", &[DVal::t(id)]).await.map_err(|e| OpError::Internal(e).into_response())?;
            let r = rows.first().ok_or_else(|| deny(StatusCode::NOT_FOUND, "Document not found"))?;
            if r[1].s() != signer.id && p.role.is_none() {
                return Err(deny(StatusCode::FORBIDDEN, "Only the person who signed this document can sign a corrected revision"));
            }
            let cur = r[2].int().unwrap_or(1);
            let prev = q(repo, "SELECT template_version, pdf_sha256 FROM esign_revisions WHERE document_id = ?1 AND revision = ?2", &[DVal::t(id), DVal::i(cur)]).await.map_err(|e| OpError::Internal(e).into_response())?;
            let prev = prev.first().ok_or_else(|| OpError::Internal("missing revision".into()).into_response())?;
            let ver = prev[0].int().unwrap_or(1);
            let t = load_template(repo, &r[0].s()).await.map_err(|e| e.into_response())?.ok_or_else(|| deny(StatusCode::NOT_FOUND, "Form not found"))?;
            let def = template_version(repo, &t.id, ver).await.map_err(|e| e.into_response())?.unwrap_or_else(|| t.def.clone());
            (id.to_string(), cur + 1, t, ver, def, Some((cur, prev[1].s())), Some(r[3].s()))
        }
    };
    // Signer roles: who signs at this stage, and what the document looked like before.
    let stage_role = p.role.clone().filter(|_| def.multi_role()).unwrap_or_else(|| def.first_role());
    let stage = def.role_index(&stage_role).ok_or_else(|| deny(StatusCode::BAD_REQUEST, "This form has no such signer role"))?;
    let countersign = stage > 0;
    let prev_content: Option<Value> = match existing {
        Some(id) => q(repo, "SELECT content_json FROM esign_revisions WHERE document_id = ?1 AND revision = ?2", &[DVal::t(id), DVal::i(revision - 1)]).await
            .map_err(|e| OpError::Internal(e).into_response())?.first().and_then(|r| serde_json::from_str(&r[0].s()).ok()),
        None => None,
    };
    let prev_roles: Vec<Value> = prev_content.as_ref().and_then(|c| c.get("roles")).and_then(Value::as_array).cloned().unwrap_or_default();
    let signed_role = |i: usize| prev_roles.get(i).and_then(|r| r.get("status")).and_then(Value::as_str) == Some("signed");
    if countersign {
        let Some(_) = existing else { return Err(deny(StatusCode::BAD_REQUEST, "Start the form as the first signer")) };
        let next = (0..def.signer_roles.len()).find(|i| !signed_role(*i));
        if next != Some(stage) {
            return Err(deny(StatusCode::CONFLICT, &match next { Some(i) => format!("This document is waiting for: {}", def.role_label(&def.role_keys()[i])), None => "Every signature on this document is already in place".into() }));
        }
        if let Some(r) = prev_roles.iter().find(|r| r.get("status").and_then(Value::as_str) == Some("signed") && r.pointer("/signer/id").and_then(Value::as_str) == Some(signer.id.as_str())) {
            return Err(deny(StatusCode::FORBIDDEN, &format!("You already signed this document as {}; someone else signs as {}", r.get("label").and_then(Value::as_str).unwrap_or("?"), def.role_label(&stage_role))));
        }
        if !p.role_authorized && !signer.may_sign_role(&def, &stage_role) {
            return Err(deny(StatusCode::FORBIDDEN, &format!("You are not on the list of people who sign as {}", def.role_label(&stage_role))));
        }
    } else if existing.is_some() && (1..def.signer_roles.len()).any(signed_role) {
        return Err(deny(StatusCode::CONFLICT, "This document already has a countersignature; it cannot be corrected"));
    }
    if p.unsigned.is_none() && !countersign && !p.role_authorized && !signer.may_sign_def(&def) {
        return Err(deny(StatusCode::FORBIDDEN, "You are not on the list of people who sign this form"));
    }
    let reason = match existing {
        Some(_) if countersign => None,
        Some(_) => Some(p.reason.as_deref().map(|r| clean_text(r, 300, "Reason for the correction")).transpose().map_err(|e| e.into_response())?.ok_or_else(|| deny(StatusCode::BAD_REQUEST, "Say why this revision replaces the signed one"))?),
        None => None,
    };
    let input = if def.multi_role() {
        let prev_data = prev_content.as_ref().and_then(|c| c.get("data")).cloned().unwrap_or_else(|| json!({}));
        def.merge_for_role(&prev_data, &p.values, &stage_role)
    } else {
        p.values.clone()
    };
    let computed = match template::compute(&def.for_stage(stage), &input) {
        Ok(c) => c,
        Err(errors) => return Err(unprocessable("Some fields need attention", &errors, &[])),
    };
    if !computed.mismatches.is_empty() {
        return Err(unprocessable("The totals on the form do not match the server's calculation. Nothing was signed.", &[], &computed.mismatches));
    }
    let title = match (&p.title, title_prev) {
        (Some(t), _) if !t.trim().is_empty() => clean_text(t, 160, "Title").map_err(|e| e.into_response())?,
        (_, Some(prev)) => prev,
        _ => default_title(&def, &computed.data, signer),
    };
    let key = seal_key(repo).await.map_err(|e| e.into_response())?;
    let signed_at = Utc::now();
    let signed_at_s = signed_at.to_rfc3339();
    let consent_text = def.consent_text.clone();
    let content = json!({
        "format": "screentra-esign-content-v1",
        "document_id": doc_id,
        "revision": revision,
        "template": {"id": tpl.id, "slug": tpl.slug, "kind": def.kind, "name": def.name, "version": tpl_version},
        "title": title,
        "data": computed.data,
        "signature": signature,
        "signer": {"id": signer.id, "code": signer.code, "name": signer.name},
        "identity_method": identity_method,
        "signed_at": signed_at_s,
        "origin": ctx.origin,
        "kiosk": ctx.kiosk_name,
        "client_ip": ctx.ip,
        "user_agent": ctx.user_agent,
        "consent_text": consent_text,
        "previous": previous.as_ref().map(|(r, h)| json!({"revision": r, "pdf_sha256": h})),
        "reason": reason,
    });
    let mut content = content;
    let mut next_role: Option<String> = None;
    if def.multi_role() {
        let mut roles: Vec<Value> = def.role_keys().iter().enumerate().map(|(i, k)| match prev_roles.get(i) {
            Some(r) if r.get("key").and_then(Value::as_str) == Some(k) => r.clone(),
            _ => json!({"key": k, "label": def.role_label(k), "status": "waiting"}),
        }).collect();
        roles[stage] = json!({"key": stage_role, "label": def.role_label(&stage_role), "status": "signed", "signer": {"id": signer.id, "code": signer.code, "name": signer.name, "email": signer.email, "external": signer.external}, "signature": signature, "identity_method": identity_method, "signed_at": signed_at_s, "revision": revision});
        next_role = roles.iter().find(|r| r.get("status").and_then(Value::as_str) != Some("signed")).and_then(|r| r.get("key")).and_then(Value::as_str).map(str::to_string);
        content["role"] = json!(stage_role);
        content["roles"] = Value::Array(roles);
        content["next_role"] = json!(next_role);
    }
    if let Some(src) = &p.source { content["source"] = src.clone(); }
    if let Some(d) = &draft { content["draft_id"] = json!(d.id); }
    let content_json = seal::canonical_json(&content);
    let content_sha = seal::sha256_hex(content_json.as_bytes());
    let mut audit_rows = vec![
        render::AuditRow { label: "Document".into(), value: format!("{doc_id} (revision {revision})") },
        render::AuditRow { label: "Form".into(), value: format!("{} ({}, template version {tpl_version})", def.name, tpl.slug) },
        render::AuditRow { label: if countersign { format!("Signer ({})", def.role_label(&stage_role)) } else { "Signer".into() }, value: if signer.external { format!("{} – {} (outside the organization)", signer.name, signer.email.clone().unwrap_or_default()) } else { format!("{} – employee code {}", signer.name, signer.code) } },
        render::AuditRow { label: "Identity check".into(), value: identity_label(identity_method).to_string() },
        render::AuditRow { label: "Signed at".into(), value: display_time(&signed_at) },
        render::AuditRow { label: "Signed on".into(), value: match ctx.kiosk_name { Some(k) => format!("Kiosk \"{k}\""), None if ctx.origin.starts_with("portal") => "Staff portal (own device)".to_string(), None if ctx.origin.starts_with("link") => "Emailed link".to_string(), None => format!("Admin console ({})", ctx.actor) } },
        render::AuditRow { label: "Client address".into(), value: ctx.ip.to_string() },
        render::AuditRow { label: "Browser".into(), value: if ctx.user_agent.is_empty() { "—".into() } else { ctx.user_agent.to_string() } },
        render::AuditRow { label: "Signature".into(), value: match signature["type"].as_str() { Some("drawn") => "Drawn on screen".into(), Some("none") => "Not required for this form entry".into(), _ => format!("Typed: {}", signature["text"].as_str().unwrap_or("")) } },
    ];
    if let Some(src) = &p.source {
        audit_rows.push(render::AuditRow { label: "Entered on".into(), value: src.get("label").and_then(Value::as_str).unwrap_or("Interactive layout").to_string() });
    }
    if let Some(d) = &draft {
        audit_rows.push(render::AuditRow { label: "Draft".into(), value: format!("{} ({} layout entr{})", d.id, d.entries, if d.entries == 1 { "y" } else { "ies" }) });
    }
    if let Some((r, h)) = &previous {
        audit_rows.push(render::AuditRow { label: "Replaces".into(), value: format!("Revision {r}, PDF SHA-256 {h}") });
    }
    let mut events = Vec::new();
    if let Ok(rows) = q(repo, "SELECT at, action FROM esign_audit WHERE document_id = ?1 ORDER BY at LIMIT 50", &[DVal::t(&doc_id)]).await {
        for r in rows {
            events.push(render::Event { at: parse_time(&r[0].s()).map(|t| display_time_short(&t)).unwrap_or_else(|| r[0].s()), text: action_label(&r[1].s()).to_string() });
        }
    }
    if let Some(d) = &draft {
        events.push(render::Event { at: parse_time(&d.created_at).map(|t| display_time_short(&t)).unwrap_or_default(), text: format!("Draft started from an interactive layout ({} entr{} since)", d.entries, if d.entries == 1 { "y" } else { "ies" }) });
    }
    for r in prev_roles.iter().filter(|r| r.get("status").and_then(Value::as_str) == Some("signed")) {
        if r.get("key").and_then(Value::as_str) == Some(stage_role.as_str()) { continue; }
        let at = r.get("signed_at").and_then(Value::as_str).and_then(parse_time).map(|t| display_time_short(&t)).unwrap_or_default();
        events.push(render::Event { at, text: format!("{} signed as {} ({})", r.pointer("/signer/name").and_then(Value::as_str).unwrap_or("?"), r.get("label").and_then(Value::as_str).unwrap_or(""), r.get("identity_method").and_then(Value::as_str).unwrap_or("")) });
    }
    if countersign {
        events.push(render::Event { at: display_time_short(&signed_at), text: format!("Countersigned as {} ({identity_method}); sealed as revision {revision}", def.role_label(&stage_role)) });
    }
    if let Some(n) = &next_role {
        events.push(render::Event { at: display_time_short(&signed_at), text: format!("Waiting for: {}", def.role_label(n)) });
    }
    if countersign {} else { events.push(render::Event { at: display_time_short(&signed_at), text: if p.unsigned.is_some() { format!("Submitted ({identity_method}); no signature required; sealed as revision {revision}") } else { format!("Identity confirmed ({identity_method}); consent accepted; signed and sealed as revision {revision}") } }); }
    let pdf_date = format!("D:{}Z", signed_at.format("%Y%m%d%H%M%S"));
    let pdf_bytes = render::render_off_async(&render::RenderInput {
        def: &def, data: &computed.data, doc_id: &doc_id, revision, title: &title, template_version: tpl_version,
        signer_name: &signer.name, signer_code: &signer.code, signature: &signature, signed_at_display: &display_time(&signed_at),
        pdf_date: &pdf_date, consent_text: &consent_text, audit: audit_rows, events, content_sha256: &content_sha,
        key_fingerprint: &key.fingerprint, supersedes: if countersign { None } else { previous.as_ref().map(|(r, _)| (*r, reason.clone().unwrap_or_default())) },
        preview: false, test: false,
        roles: content.get("roles").and_then(Value::as_array).map(|roles| roles.iter().map(render::RoleBlock::from_state).collect()).unwrap_or_default(),
        signer_external: signer.external,
    });
    let (pdf_sha, sig, pdf_path) = render::off_async(|| {
        let pdf_sha = seal::sha256_hex(&pdf_bytes);
        let sig = key.sign(&seal::seal_message(&doc_id, revision, &content_sha, &pdf_sha));
        // The file is written before the row; a failed insert leaves a harmless content-addressed file.
        let path = pdfstore::store(&pdf_sha, &pdf_bytes);
        (pdf_sha, sig, path)
    });
    let pdf_path = pdf_path.map_err(|e| OpError::Internal(format!("store sealed PDF: {e}")).into_response())?;
    let (period, amount) = summary_values(&def, &computed.data);
    let doc_status = if next_role.is_some() { "in_progress" } else { "signed" };
    let mut stmts = Vec::new();
    match existing {
        None => stmts.push(st(
            "INSERT INTO esign_documents (id, template_id, kind, title, signer_id, status, current_revision, period, amount, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?9, 1, ?6, ?7, ?8, ?8)",
            vec![DVal::t(&doc_id), DVal::t(&tpl.id), DVal::t(&def.kind), DVal::t(&title), DVal::t(&signer.id), DVal::ot(period.as_deref()), DVal::ot(amount.as_deref()), DVal::t(&signed_at_s), DVal::t(doc_status)],
        )),
        Some(_) => stmts.push(st_expect(
            "UPDATE esign_documents SET current_revision = ?1, period = ?2, amount = ?3, updated_at = ?4, status = ?7 WHERE id = ?5 AND current_revision = ?6",
            vec![DVal::i(revision), DVal::ot(period.as_deref()), DVal::ot(amount.as_deref()), DVal::t(&signed_at_s), DVal::t(&doc_id), DVal::i(revision - 1), DVal::t(doc_status)],
        )),
    }
    if def.multi_role() {
        stmts.push(st(
            "INSERT INTO esign_workflow (document_id, next_role, state_json, updated_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (document_id) DO UPDATE SET next_role = ?2, state_json = ?3, updated_at = ?4",
            vec![DVal::t(&doc_id), DVal::ot(next_role.as_deref()), DVal::t(content["roles"].to_string()), DVal::t(&signed_at_s)],
        ));
    }
    stmts.push(st(
        "INSERT INTO esign_revisions (document_id, revision, template_version, content_json, content_sha256, pdf_sha256, pdf_path, seal_alg, seal_key, seal_sig, signer_id, signed_at, client_ip, user_agent, origin, reason) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        vec![DVal::t(&doc_id), DVal::i(revision), DVal::i(tpl_version), DVal::t(&content_json), DVal::t(&content_sha), DVal::t(&pdf_sha), DVal::t(&pdf_path), DVal::t(seal::SEAL_ALG), DVal::t(&key.fingerprint), DVal::t(&sig), DVal::t(&signer.id), DVal::t(&signed_at_s), DVal::t(ctx.ip), DVal::t(ctx.user_agent), DVal::t(ctx.origin), DVal::ot(reason.as_deref())],
    ));
    if let Some(d) = &draft {
        stmts.push(st_expect(
            "UPDATE esign_drafts SET status = 'signed', open_key = NULL, document_id = ?1, version = version + 1, updated_at = ?2 WHERE id = ?3 AND status = 'open' AND version = ?4",
            vec![DVal::t(&doc_id), DVal::t(&signed_at_s), DVal::t(&d.id), DVal::i(d.version)],
        ));
        stmts.push(st("UPDATE esign_layout_entries SET document_id = ?1 WHERE draft_id = ?2", vec![DVal::t(&doc_id), DVal::t(&d.id)]));
    }
    let action = match (existing.is_some(), p.unsigned.is_some()) { _ if countersign => "countersigned", (true, _) => "revised", (false, true) => "submitted_unsigned", _ => "signed" };
    stmts.push(audit_stmt(ctx.actor, action, Some(&doc_id), Some(&signer.id), Some(ctx.origin), Some(ctx.ip), &json!({"revision": revision, "content_sha256": content_sha, "pdf_sha256": pdf_sha, "template": tpl.slug, "identity_method": identity_method, "draft": draft.as_ref().map(|d| d.id.clone()), "role": def.multi_role().then(|| stage_role.clone()), "next_role": next_role})));
    tx(repo, &stmts).await.map_err(|e| match (&e, &draft) {
        (TxError::Expectation(_), Some(_)) => deny(StatusCode::CONFLICT, "This draft changed while it was being signed; reload it and sign again"),
        _ => tx_err(e, "Document").into_response(),
    })?;
    let result = json!({"document_id": doc_id, "revision": revision, "title": title, "content_sha256": content_sha, "pdf_sha256": pdf_sha, "seal_key": key.fingerprint, "signed_at": signed_at_s, "data": computed.data, "status": doc_status, "next_role": next_role, "next_role_label": next_role.as_ref().map(|r| def.role_label(r))});
    // A multi-role form moves on: email the next role (in the background).
    portal::after_sign(repo, &result);
    Ok(result)
}

fn identity_label(method: &str) -> &'static str {
    match method {
        "card+pin" => "Badge card and personal PIN",
        "layout:code+pin" => "Employee code and personal PIN, entered on a display",
        "layout:kiosk-session" => "Signed in at the e-sign kiosk linked to the display",
        "anonymous" => "None (anonymous entry from a display)",
        m if m.starts_with("google:") => "Google account (verified email), staff portal",
        m if m.starts_with("portal:") => "Employee code and personal PIN, staff portal",
        m if m.starts_with("email-link:") => "Single-use link sent to the person's email",
        m if m.starts_with("email-confirmed:") => "Email address confirmed by a single-use link",
        _ => "Employee code and personal PIN",
    }
}

fn action_label(a: &str) -> &str {
    match a {
        "signed" => "Signed and sealed",
        "submitted_unsigned" => "Submitted without a signature and sealed",
        "draft_entry" => "Entry added from an interactive layout",
        "revised" => "Corrected revision signed and sealed",
        "countersigned" => "Countersigned and sealed",
        "link_sent" => "Signing link emailed",
        "link_opened" => "Emailed link opened",
        "pdf_downloaded" => "PDF downloaded",
        "verified" => "Seal verified",
        "exported" => "Included in a CSV export",
        other => other,
    }
}

// ── Verification ────────────────────────────────────────────────────────────

/// Check stored hashes, the server signature and the canonical content.
async fn verify_revision(repo: &ClientRepository, doc: &str, rev: i64, pdf_override: Option<&[u8]>) -> Result<Value, OpError> {
    let rows = q(repo, "SELECT content_json, content_sha256, pdf_sha256, pdf_b64, seal_key, seal_sig, signed_at, signer_id, pdf_path FROM esign_revisions WHERE document_id = ?1 AND revision = ?2", &[DVal::t(doc), DVal::i(rev)]).await?;
    let r = rows.first().ok_or_else(|| OpError::NotFound("Revision not found".into()))?;
    let pdf_sha = render::off_async(|| match pdf_override {
        Some(pdf) => seal::sha256_hex(pdf),
        // A missing or unreadable file hashes as empty, so the file check fails instead of erroring.
        None => seal::sha256_hex(&pdfstore::load(r[8].text(), r[3].text()).unwrap_or_else(|e| { log::warn!("esign verify: {e}"); Vec::new() })),
    });
    let content_ok = seal::sha256_hex(r[0].s().as_bytes()) == r[1].s();
    let file_ok = pdf_sha == r[2].s();
    let key = q(repo, "SELECT public_b64 FROM esign_keys WHERE fingerprint = ?1", &[DVal::t(r[4].s())]).await?;
    let sig_ok = key.first().map(|k| seal::verify(&k[0].s(), &seal::seal_message(doc, rev, &r[1].s(), &r[2].s()), &r[5].s())).unwrap_or(false);
    let docrow = q(repo, "SELECT current_revision, title FROM esign_documents WHERE id = ?1", &[DVal::t(doc)]).await?;
    let current = docrow.first().and_then(|d| d[0].int()).unwrap_or(rev);
    let signer = load_signer(repo, &r[7].s()).await?;
    let valid = content_ok && file_ok && sig_ok;
    Ok(json!({
        "valid": valid,
        "document_id": doc, "revision": rev, "current_revision": current, "superseded": rev < current,
        "title": docrow.first().map(|d| d[1].s()),
        "signer": signer.map(|s| json!({"name": s.name, "code": s.code})),
        "signed_at": r[6].s(),
        "checks": {"file_hash": file_ok, "content_hash": content_ok, "server_signature": sig_ok},
        "pdf_sha256": pdf_sha, "content_sha256": r[1].s(), "seal_key": r[4].s(),
    }))
}

// ── HTTP: routes ────────────────────────────────────────────────────────────

/// All add-on routes. Kiosk routes (`/api/esign/kiosk/*`) are open in the
/// auth middleware and check the kiosk key and the signer session here.
pub(crate) fn router<S>() -> Router<S>
where
    ClientRepository: FromRef<S>,
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/esign-kiosk.html", get(kiosk_page_handler))
        .route("/api/esign/status", get(status_handler))
        .route("/api/esign/templates", get(templates_handler).post(create_template_handler))
        .route("/api/esign/templates/preview", post(builder::preview_handler).layer(DefaultBodyLimit::max(MAX_SIGN_BODY)))
        .route("/api/esign/templates/{id}/test", get(sandbox::info_handler))
        .route("/api/esign/test/compute", post(sandbox::compute_handler).layer(DefaultBodyLimit::max(MAX_SIGN_BODY)))
        .route("/api/esign/test/sign", post(sandbox::sign_handler).layer(DefaultBodyLimit::max(MAX_SIGN_BODY)))
        .route("/api/esign/test/layout", post(sandbox::layout_handler).layer(DefaultBodyLimit::max(MAX_SIGN_BODY)))
        .route("/api/esign/templates/{id}", get(template_handler).put(update_template_handler))
        .route("/api/esign/templates/{id}/draft", axum::routing::put(put_template_draft_handler).delete(delete_template_draft_handler))
        .route("/api/esign/templates/{id}/duplicate", post(builder::duplicate_handler))
        .route("/api/esign/templates/{id}/versions", get(builder::versions_handler))
        .route("/api/esign/templates/{id}/layout", post(layout::starter_layout_handler))
        .route("/api/esign/preview/{file}", get(builder::preview_pdf_handler))
        .route("/api/esign/signers", get(signers_handler).post(create_signer_handler))
        .route("/api/esign/signers/{id}", axum::routing::patch(patch_signer_handler))
        .route("/api/esign/kiosks", get(kiosks_handler).post(create_kiosk_handler))
        .route("/api/esign/kiosks/{id}", axum::routing::delete(revoke_kiosk_handler).put(update_kiosk_handler))
        .route("/api/esign/drafts", get(layout::drafts_handler))
        .route("/api/esign/drafts/{id}", get(layout::draft_handler))
        .route("/api/esign/drafts/{id}/finalize", post(layout::finalize_handler))
        .route("/api/esign/drafts/{id}/discard", post(layout::discard_handler))
        .route("/api/esign/identify", post(admin_identify_handler))
        .route("/api/esign/logout", post(admin_logout_handler))
        .route("/api/esign/compute", post(compute_handler))
        .route("/api/esign/documents", get(documents_handler).post(admin_sign_handler).layer(DefaultBodyLimit::max(MAX_SIGN_BODY)))
        .route("/api/esign/documents/{id}", get(document_handler))
        .route("/api/esign/documents/{id}/revisions", post(admin_revise_handler).layer(DefaultBodyLimit::max(MAX_SIGN_BODY)))
        .route("/api/esign/documents/{id}/revisions/{rev}/pdf", get(pdf_handler))
        .route("/api/esign/documents/{id}/revisions/{rev}/verify", get(verify_stored_handler))
        .route("/api/esign/timesheets", get(timesheets_handler))
        .route("/api/esign/export.csv", get(export_handler))
        .route("/api/esign/verify", post(verify_upload_handler).layer(DefaultBodyLimit::max(MAX_VERIFY_BODY)))
        .route("/api/esign/audit", get(audit_handler))
        .route("/api/esign/kiosk/config", get(kiosk_config_handler))
        .route("/api/esign/kiosk/identify", post(kiosk_identify_handler))
        .route("/api/esign/kiosk/ping", post(kiosk_ping_handler))
        .route("/api/esign/kiosk/logout", post(kiosk_logout_handler))
        .route("/api/esign/kiosk/compute", post(kiosk_compute_handler))
        .route("/api/esign/kiosk/documents", get(kiosk_documents_handler).post(kiosk_sign_handler).layer(DefaultBodyLimit::max(MAX_SIGN_BODY)))
        .route("/api/esign/kiosk/documents/{id}", get(kiosk_document_handler))
        .route("/api/esign/kiosk/documents/{id}/revisions", post(kiosk_revise_handler).layer(DefaultBodyLimit::max(MAX_SIGN_BODY)))
        .route("/api/esign/kiosk/drafts", get(layout::kiosk_drafts_handler))
        .route("/api/esign/kiosk/drafts/{id}", get(layout::kiosk_draft_handler))
        .route("/api/esign/settings/smtp", get(mail::get_smtp_handler).put(mail::put_smtp_handler))
        .route("/api/esign/settings/smtp/test", post(mail::test_smtp_handler))
        .route("/api/esign/settings/portal", get(portal::get_settings_handler).put(portal::put_settings_handler))
        .route("/api/esign/pending", get(portal::pending_list_handler))
        .route("/api/esign/documents/{id}/send-link", post(portal::send_link_handler))
        // Staff portal (own device): cookie session, see esign::portal.
        .route("/esign", get(portal::portal_page_handler))
        .route("/esign/", get(portal::portal_page_handler))
        .route("/api/esign/portal/config", get(portal::config_handler))
        .route("/api/esign/portal/pin", post(portal::pin_handler))
        .route("/api/esign/portal/google/start", get(portal::google_start_handler))
        .route("/api/esign/portal/google/callback", get(portal::google_callback_handler))
        .route("/api/esign/portal/logout", post(portal::logout_handler))
        .route("/api/esign/portal/me", get(portal::me_handler))
        .route("/api/esign/portal/templates/{id}", get(portal::template_handler))
        .route("/api/esign/portal/compute", post(portal::compute_handler))
        .route("/api/esign/portal/drafts/{id}", get(portal::draft_handler))
        .route("/api/esign/portal/documents", post(portal::sign_handler).layer(DefaultBodyLimit::max(MAX_SIGN_BODY)))
        .route("/api/esign/portal/documents/{id}", get(portal::document_handler))
        .route("/api/esign/portal/documents/{id}/pdf", get(portal::pdf_handler))
        .route("/api/esign/portal/documents/{id}/revisions", post(portal::revise_handler).layer(DefaultBodyLimit::max(MAX_SIGN_BODY)))
        // Emailed single-use links (token in the X-Esign-Link header).
        .route("/api/esign/link/info", get(portal::link_info_handler))
        .route("/api/esign/link/pdf", get(portal::link_pdf_handler))
        .route("/api/esign/link/confirm", post(portal::link_confirm_handler))
        .route("/api/esign/link/sign", post(portal::link_sign_handler).layer(DefaultBodyLimit::max(MAX_SIGN_BODY)))
        // Off unless the add-on is enabled; data is kept either way.
        .layer(axum::middleware::from_fn(gate::layer))
}

/// The kiosk page is part of the add-on: 404 while the add-on is off.
async fn kiosk_page_handler() -> Response {
    match tokio::fs::read("static/esign-kiosk.html").await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-cache")], bytes).into_response(),
        Err(_) => deny(StatusCode::NOT_FOUND, "Not found"),
    }
}

type Principal = Extension<crate::middleware::AuthenticatedPrincipal>;
type Conn = Option<Extension<ConnectInfo<std::net::SocketAddr>>>;

fn conn_ref(c: &Conn) -> Option<&ConnectInfo<std::net::SocketAddr>> { c.as_ref().map(|e| &e.0) }

fn admin_origin(p: &crate::middleware::AuthenticatedPrincipal) -> String { format!("admin:{}", p.username) }

async fn status_handler(State(repo): State<ClientRepository>) -> Result<Json<Value>, OpError> {
    let key = seal_key(&repo).await?;
    let docs = q(&repo, "SELECT COUNT(*) FROM esign_documents", &[]).await?.first().and_then(|r| r[0].int()).unwrap_or(0);
    let signers = q(&repo, "SELECT COUNT(*) FROM esign_signers WHERE active = 1", &[]).await?.first().and_then(|r| r[0].int()).unwrap_or(0);
    Ok(Json(json!({
        "addon": ADDON_ID, "version": ADDON_VERSION, "seal": {"alg": seal::SEAL_ALG, "key": key.fingerprint},
        "documents": docs, "active_signers": signers,
        "identity": {"pin": true, "card_reader": "not tested (no reader yet); keyboard-wedge card UIDs are accepted in the identify step"},
        "libraries": LIBRARIES.iter().map(|(n, u, l)| json!({"name": n, "use": u, "license": l})).collect::<Vec<_>>(),
        "kiosk_idle_seconds": DEFAULT_KIOSK_IDLE_SECONDS,
    })))
}

/// Admin view of a template: adds when it was last edited and any unpublished edits.
async fn admin_template_json(repo: &ClientRepository, t: &TemplateRow) -> Result<Value, OpError> {
    let mut v = template_json(t);
    let meta = q(repo, "SELECT t.updated_at, d.definition_json, d.unpublished, d.updated_at, d.updated_by FROM esign_templates t LEFT JOIN esign_template_drafts d ON d.template_id = t.id WHERE t.id = ?1", &[DVal::t(&t.id)]).await?;
    if let Some(r) = meta.first() {
        v["updated_at"] = json!(r[0].s());
        v["draft"] = match r[1].text() {
            Some(body) => json!({"definition": serde_json::from_str::<Value>(&body).unwrap_or(Value::Null), "unpublished": r[2].int().unwrap_or(0) == 1, "updated_at": r[3].text(), "updated_by": r[4].text()}),
            None => Value::Null,
        };
    }
    Ok(v)
}

async fn templates_handler(State(repo): State<ClientRepository>) -> Result<Json<Value>, OpError> {
    let list = list_templates(&repo, true).await?;
    let mut out = Vec::new();
    for t in &list { out.push(admin_template_json(&repo, t).await?); }
    Ok(Json(json!({"templates": out, "field_types": template::FIELD_TYPES, "functions": expr::FUNCTIONS})))
}

async fn template_handler(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    ensure_templates(&repo).await?;
    let t = load_template(&repo, &id).await?.ok_or_else(|| OpError::NotFound("Form not found".into()))?;
    Ok(Json(admin_template_json(&repo, &t).await?))
}

#[derive(Debug, Deserialize)]
struct TemplatePayload { definition: Definition, #[serde(default)] slug: Option<String>, #[serde(default)] archived: Option<bool>, #[serde(default)] unpublished: Option<bool> }

async fn create_template_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Json(p): Json<TemplatePayload>) -> Result<Json<Value>, OpError> {
    p.definition.validate().map_err(OpError::Invalid)?;
    let slug = p.slug.clone().unwrap_or_else(|| crate::interactive_data::sanitize_key(&p.definition.name).replace('_', "-"));
    if slug.is_empty() || slug.len() > 60 || !slug.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        return Err(OpError::Invalid("Slug must be lowercase letters, digits and dashes".into()));
    }
    if load_template(&repo, &slug).await?.is_some() { return Err(OpError::Conflict("A form with that slug exists".into())); }
    let id = Uuid::new_v4().to_string();
    let body = serde_json::to_string(&p.definition).map_err(|e| OpError::Internal(e.to_string()))?;
    let ts = now();
    tx(&repo, &[
        st("INSERT INTO esign_templates (id, slug, kind, name, version, definition_json, builtin, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, 1, ?5, 0, ?6, ?6)", vec![DVal::t(&id), DVal::t(&slug), DVal::t(&p.definition.kind), DVal::t(&p.definition.name), DVal::t(&body), DVal::t(&ts)]),
        st("INSERT INTO esign_template_versions (template_id, version, definition_json, created_at, created_by) VALUES (?1, 1, ?2, ?3, ?4)", vec![DVal::t(&id), DVal::t(&body), DVal::t(&ts), DVal::t(&principal.username)]),
        audit_stmt(&principal.username, "template_created", None, None, None, None, &json!({"template": slug, "unpublished": p.unpublished})),
    ]).await.map_err(|e| tx_err(e, "Form"))?;
    if p.unpublished == Some(true) {
        // A new form stays hidden (archived, with a draft marker) until the builder publishes it.
        tx(&repo, &[
            st("UPDATE esign_templates SET archived_at = ?1 WHERE id = ?2", vec![DVal::t(&ts), DVal::t(&id)]),
            st("INSERT INTO esign_template_drafts (template_id, definition_json, unpublished, updated_at, updated_by) VALUES (?1, ?2, 1, ?3, ?4) ON CONFLICT (template_id) DO UPDATE SET definition_json = excluded.definition_json, unpublished = 1, updated_at = excluded.updated_at", vec![DVal::t(&id), DVal::t(&body), DVal::t(&ts), DVal::t(&principal.username)]),
        ]).await.map_err(|e| tx_err(e, "Form"))?;
    }
    let created = load_template(&repo, &id).await?.ok_or_else(|| OpError::Internal("template vanished".into()))?;
    Ok(Json(admin_template_json(&repo, &created).await?))
}

async fn update_template_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Json(p): Json<TemplatePayload>) -> Result<Json<Value>, OpError> {
    let t = load_template(&repo, &id).await?.ok_or_else(|| OpError::NotFound("Form not found".into()))?;
    p.definition.validate().map_err(OpError::Invalid)?;
    let body = serde_json::to_string(&p.definition).map_err(|e| OpError::Internal(e.to_string()))?;
    let ts = now();
    let mut stmts = Vec::new();
    let mut version = t.version;
    // A form that was never published has no real version yet: publishing writes version 1 in place and un-hides it.
    let never_published = q(&repo, "SELECT unpublished FROM esign_template_drafts WHERE template_id = ?1", &[DVal::t(&t.id)]).await?.first().and_then(|r| r[0].int()).unwrap_or(0) == 1;
    if never_published {
        stmts.push(st("UPDATE esign_templates SET definition_json = ?1, name = ?2, kind = ?3, updated_at = ?4, archived_at = NULL WHERE id = ?5", vec![DVal::t(&body), DVal::t(&p.definition.name), DVal::t(&p.definition.kind), DVal::t(&ts), DVal::t(&t.id)]));
        stmts.push(st("UPDATE esign_template_versions SET definition_json = ?1 WHERE template_id = ?2 AND version = 1", vec![DVal::t(&body), DVal::t(&t.id)]));
    } else if p.definition != t.def {
        version += 1;
        stmts.push(st_expect("UPDATE esign_templates SET version = ?1, definition_json = ?2, name = ?3, kind = ?4, updated_at = ?5 WHERE id = ?6 AND version = ?7", vec![DVal::i(version), DVal::t(&body), DVal::t(&p.definition.name), DVal::t(&p.definition.kind), DVal::t(&ts), DVal::t(&t.id), DVal::i(t.version)]));
        stmts.push(st("INSERT INTO esign_template_versions (template_id, version, definition_json, created_at, created_by) VALUES (?1, ?2, ?3, ?4, ?5)", vec![DVal::t(&t.id), DVal::i(version), DVal::t(&body), DVal::t(&ts), DVal::t(&principal.username)]));
    }
    if let Some(a) = p.archived {
        stmts.push(st("UPDATE esign_templates SET archived_at = ?1 WHERE id = ?2", vec![if a { DVal::t(&ts) } else { DVal::Text(None) }, DVal::t(&t.id)]));
    }
    // Publishing (or archiving) replaces any unpublished edits.
    stmts.push(st("DELETE FROM esign_template_drafts WHERE template_id = ?1", vec![DVal::t(&t.id)]));
    stmts.push(audit_stmt(&principal.username, "template_updated", None, None, None, None, &json!({"template": t.slug, "version": version, "archived": p.archived})));
    tx(&repo, &stmts).await.map_err(|e| tx_err(e, "Form"))?;
    let updated = load_template(&repo, &t.id).await?.ok_or_else(|| OpError::Internal("template vanished".into()))?;
    Ok(Json(admin_template_json(&repo, &updated).await?))
}

#[derive(Debug, Deserialize)]
struct TemplateDraftPayload { definition: Value }

/// Save unpublished edits. Only the shape is checked here; Publish runs the full validation.
async fn put_template_draft_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Json(p): Json<TemplateDraftPayload>) -> Result<Json<Value>, OpError> {
    let t = load_template(&repo, &id).await?.ok_or_else(|| OpError::NotFound("Form not found".into()))?;
    let def: Definition = serde_json::from_value(p.definition).map_err(|e| OpError::Invalid(format!("Not a form definition: {e}")))?;
    let body = serde_json::to_string(&def).map_err(|e| OpError::Internal(e.to_string()))?;
    if body.len() > 400_000 { return Err(OpError::Invalid("The form is too large".into())); }
    let ts = now();
    tx(&repo, &[
        st("INSERT INTO esign_template_drafts (template_id, definition_json, unpublished, updated_at, updated_by) VALUES (?1, ?2, 0, ?3, ?4) ON CONFLICT (template_id) DO UPDATE SET definition_json = excluded.definition_json, updated_at = excluded.updated_at, updated_by = excluded.updated_by", vec![DVal::t(&t.id), DVal::t(&body), DVal::t(&ts), DVal::t(&principal.username)]),
        audit_stmt(&principal.username, "template_draft_saved", None, None, None, None, &json!({"template": t.slug})),
    ]).await.map_err(|e| tx_err(e, "Form"))?;
    Ok(Json(admin_template_json(&repo, &t).await?))
}

/// Throw away unpublished edits (a never-published new form is deleted with them).
async fn delete_template_draft_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    let t = load_template(&repo, &id).await?.ok_or_else(|| OpError::NotFound("Form not found".into()))?;
    let meta = q(&repo, "SELECT unpublished FROM esign_template_drafts WHERE template_id = ?1", &[DVal::t(&t.id)]).await?;
    let brand_new = meta.first().and_then(|r| r[0].int()).unwrap_or(0) == 1;
    let used = q(&repo, "SELECT COUNT(*) FROM esign_documents WHERE template_id = ?1", &[DVal::t(&t.id)]).await?;
    let has_docs = used.first().and_then(|r| r[0].int()).unwrap_or(0) > 0;
    let mut stmts = vec![st("DELETE FROM esign_template_drafts WHERE template_id = ?1", vec![DVal::t(&t.id)])];
    if brand_new && !has_docs && !t.builtin {
        stmts.push(st("DELETE FROM esign_template_versions WHERE template_id = ?1", vec![DVal::t(&t.id)]));
        stmts.push(st("DELETE FROM esign_templates WHERE id = ?1", vec![DVal::t(&t.id)]));
    }
    stmts.push(audit_stmt(&principal.username, "template_draft_discarded", None, None, None, None, &json!({"template": t.slug, "deleted_form": brand_new})));
    tx(&repo, &stmts).await.map_err(|e| tx_err(e, "Form"))?;
    Ok(Json(json!({"discarded": true, "form_deleted": brand_new && !has_docs && !t.builtin})))
}

async fn signers_handler(State(repo): State<ClientRepository>) -> Result<Json<Value>, OpError> {
    let rows = q(&repo, &format!("SELECT {SIGNER_COLS} FROM esign_signers WHERE id <> ?1 ORDER BY active DESC, display_name LIMIT 2000"), &[DVal::t(ANONYMOUS_SIGNER_ID)]).await?;
    Ok(Json(json!({"signers": rows.iter().map(|r| signer_json(&signer_from(r))).collect::<Vec<_>>()})))
}

#[derive(Debug, Deserialize, Default)]
pub struct SignerPayload {
    #[serde(default)] pub code: Option<String>,
    #[serde(default)] pub name: Option<String>,
    #[serde(default)] pub email: Option<String>,
    #[serde(default)] pub pin: Option<String>,
    #[serde(default)] pub card_uid: Option<String>,
    #[serde(default)] pub clear_card: Option<bool>,
    #[serde(default)] pub active: Option<bool>,
    #[serde(default)] pub unlock: Option<bool>,
    #[serde(default)] pub groups: Option<Vec<String>>,
}

fn clean_groups(raw: &Option<Vec<String>>) -> Result<Option<String>, OpError> {
    let Some(list) = raw else { return Ok(None) };
    let mut out: Vec<String> = Vec::new();
    for g in list {
        let g = g.trim().to_string();
        if g.is_empty() { continue; }
        if !template::valid_group(&g) { return Err(OpError::Invalid("Group names are 1 to 40 letters, digits, spaces, - or _".into())); }
        if !out.iter().any(|o| o.eq_ignore_ascii_case(&g)) { out.push(g); }
    }
    if out.len() > 20 { return Err(OpError::Invalid("At most 20 groups per person".into())); }
    Ok(Some(serde_json::to_string(&out).unwrap_or_else(|_| "[]".into())))
}

fn clean_email(raw: &Option<String>) -> Result<Option<String>, OpError> {
    match raw.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => {
            let f = crate::interactive_data::FieldSpec { id: "e".into(), key: "e".into(), label: "Email".into(), field_type: "email".into(), required: false, unique: false, default: None, config: json!({}), pii: true, position: 0, added_in_version: 1, hidden_in_version: None };
            crate::interactive_data::validate_value(&f, &json!(s)).map(|v| v.as_str().map(str::to_string)).map_err(OpError::Invalid)
        }
    }
}

async fn create_signer_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Json(p): Json<SignerPayload>) -> Result<Json<Value>, OpError> {
    let code = clean_code(p.code.as_deref().unwrap_or(""))?;
    let name = clean_text(p.name.as_deref().unwrap_or(""), 80, "Name")?;
    let email = clean_email(&p.email)?;
    let pin_hash = p.pin.as_deref().filter(|s| !s.is_empty()).map(clean_pin).transpose()?.map(|pin| crate::auth::hash_password(&pin));
    let card = match p.card_uid.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(uid) => Some(card_hash(&normalize_card_uid(uid).ok_or_else(|| OpError::Invalid("Card ID must be 4 to 40 letters or digits".into()))?)),
        None => None,
    };
    let groups = clean_groups(&p.groups)?;
    let exists = q(&repo, "SELECT COUNT(*) FROM esign_signers WHERE code = ?1", &[DVal::t(&code)]).await?;
    if exists.first().and_then(|r| r[0].int()).unwrap_or(0) > 0 { return Err(OpError::Conflict("That employee code is already used".into())); }
    let id = Uuid::new_v4().to_string();
    let ts = now();
    tx(&repo, &[
        st("INSERT INTO esign_signers (id, code, display_name, email, pin_hash, card_hash, active, failed_attempts, created_at, updated_at, groups_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, 0, ?7, ?7, ?8)", vec![DVal::t(&id), DVal::t(&code), DVal::t(&name), DVal::ot(email.as_deref()), DVal::ot(pin_hash.as_deref()), DVal::ot(card.as_deref()), DVal::t(&ts), DVal::ot(groups.as_deref())]),
        audit_stmt(&principal.username, "signer_created", None, Some(&id), None, None, &json!({"code": code, "pin_set": pin_hash.is_some(), "card_set": card.is_some()})),
    ]).await.map_err(|e| tx_err(e, "Signer"))?;
    Ok(Json(signer_json(&load_signer(&repo, &id).await?.ok_or_else(|| OpError::Internal("signer vanished".into()))?)))
}

async fn patch_signer_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Json(p): Json<SignerPayload>) -> Result<Json<Value>, OpError> {
    let s = load_signer(&repo, &id).await?.filter(|s| s.id != ANONYMOUS_SIGNER_ID).ok_or_else(|| OpError::NotFound("Signer not found".into()))?;
    let ts = now();
    let mut stmts = Vec::new();
    let mut changed = Vec::new();
    if let Some(n) = &p.name { stmts.push(st("UPDATE esign_signers SET display_name = ?1, updated_at = ?2 WHERE id = ?3", vec![DVal::t(clean_text(n, 80, "Name")?), DVal::t(&ts), DVal::t(&id)])); changed.push("name"); }
    if p.email.is_some() { stmts.push(st("UPDATE esign_signers SET email = ?1, updated_at = ?2 WHERE id = ?3", vec![DVal::ot(clean_email(&p.email)?.as_deref()), DVal::t(&ts), DVal::t(&id)])); changed.push("email"); }
    if let Some(pin) = p.pin.as_deref().filter(|s| !s.is_empty()) {
        let h = crate::auth::hash_password(&clean_pin(pin)?);
        stmts.push(st("UPDATE esign_signers SET pin_hash = ?1, failed_attempts = 0, locked_until = NULL, updated_at = ?2 WHERE id = ?3", vec![DVal::t(h), DVal::t(&ts), DVal::t(&id)]));
        // A new PIN ends any open session of this person.
        stmts.push(st("UPDATE esign_sessions SET ended_at = ?1 WHERE signer_id = ?2 AND ended_at IS NULL", vec![DVal::t(&ts), DVal::t(&id)]));
        changed.push("pin");
    }
    if let Some(uid) = p.card_uid.as_deref().filter(|s| !s.trim().is_empty()) {
        let h = card_hash(&normalize_card_uid(uid).ok_or_else(|| OpError::Invalid("Card ID must be 4 to 40 letters or digits".into()))?);
        let taken = q(&repo, "SELECT COUNT(*) FROM esign_signers WHERE card_hash = ?1 AND id <> ?2", &[DVal::t(&h), DVal::t(&id)]).await?;
        if taken.first().and_then(|r| r[0].int()).unwrap_or(0) > 0 { return Err(OpError::Conflict("That card is assigned to someone else".into())); }
        stmts.push(st("UPDATE esign_signers SET card_hash = ?1, updated_at = ?2 WHERE id = ?3", vec![DVal::t(h), DVal::t(&ts), DVal::t(&id)]));
        changed.push("card");
    }
    if p.clear_card == Some(true) { stmts.push(st("UPDATE esign_signers SET card_hash = NULL, updated_at = ?1 WHERE id = ?2", vec![DVal::t(&ts), DVal::t(&id)])); changed.push("card_cleared"); }
    if let Some(a) = p.active {
        stmts.push(st("UPDATE esign_signers SET active = ?1, updated_at = ?2 WHERE id = ?3", vec![DVal::i(a as i64), DVal::t(&ts), DVal::t(&id)]));
        if !a { stmts.push(st("UPDATE esign_sessions SET ended_at = ?1 WHERE signer_id = ?2 AND ended_at IS NULL", vec![DVal::t(&ts), DVal::t(&id)])); }
        changed.push("active");
    }
    if let Some(g) = clean_groups(&p.groups)? { stmts.push(st("UPDATE esign_signers SET groups_json = ?1, updated_at = ?2 WHERE id = ?3", vec![DVal::t(g), DVal::t(&ts), DVal::t(&id)])); changed.push("groups"); }
    if p.unlock == Some(true) { stmts.push(st("UPDATE esign_signers SET failed_attempts = 0, locked_until = NULL WHERE id = ?1", vec![DVal::t(&id)])); changed.push("unlock"); }
    if stmts.is_empty() { return Ok(Json(signer_json(&s))); }
    stmts.push(audit_stmt(&principal.username, "signer_updated", None, Some(&id), None, None, &json!({"changed": changed})));
    tx(&repo, &stmts).await.map_err(|e| tx_err(e, "Signer"))?;
    Ok(Json(signer_json(&load_signer(&repo, &id).await?.ok_or_else(|| OpError::Internal("signer vanished".into()))?)))
}

async fn kiosks_handler(State(repo): State<ClientRepository>) -> Result<Json<Value>, OpError> {
    let rows = q(&repo, "SELECT id, name, idle_seconds, template_ids_json, revoked_at, created_at, created_by, client_id FROM esign_kiosks ORDER BY revoked_at IS NOT NULL, created_at DESC LIMIT 200", &[]).await?;
    Ok(Json(json!({"kiosks": rows.iter().map(|r| json!({"id": r[0].s(), "name": r[1].s(), "idle_seconds": r[2].int(), "template_ids": r[3].text().and_then(|s| serde_json::from_str::<Value>(&s).ok()), "revoked_at": r[4].text(), "created_at": r[5].s(), "created_by": r[6].text(), "client_id": r[7].text()})).collect::<Vec<_>>()})))
}

#[derive(Debug, Deserialize)]
struct KioskPayload { name: String, #[serde(default)] idle_seconds: Option<i64>, #[serde(default)] template_ids: Option<Vec<String>> }

#[derive(Debug, Deserialize)]
struct KioskUpdate {
    #[serde(default)] name: Option<String>,
    #[serde(default)] idle_seconds: Option<i64>,
    /// `[]` or null: every form. Otherwise template ids or slugs.
    #[serde(default)] template_ids: Option<Vec<String>>,
    #[serde(default)] all_forms: Option<bool>,
    /// Display client this kiosk sits next to; a layout on that display can
    /// use the person signed in here as the identity for its entries.
    #[serde(default)] client_id: Option<String>,
}

async fn update_kiosk_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Json(p): Json<KioskUpdate>) -> Result<Json<Value>, OpError> {
    let exists = q(&repo, "SELECT COUNT(*) FROM esign_kiosks WHERE id = ?1 AND revoked_at IS NULL", &[DVal::t(&id)]).await?;
    if exists.first().and_then(|r| r[0].int()).unwrap_or(0) == 0 { return Err(OpError::NotFound("Kiosk not found or revoked".into())); }
    let mut stmts = Vec::new();
    if let Some(n) = &p.name { stmts.push(st("UPDATE esign_kiosks SET name = ?1 WHERE id = ?2", vec![DVal::t(clean_text(n, 80, "Kiosk name")?), DVal::t(&id)])); }
    if let Some(i) = p.idle_seconds { stmts.push(st("UPDATE esign_kiosks SET idle_seconds = ?1 WHERE id = ?2", vec![DVal::i(i.clamp(20, 600)), DVal::t(&id)])); }
    if p.all_forms == Some(true) {
        stmts.push(st("UPDATE esign_kiosks SET template_ids_json = NULL WHERE id = ?1", vec![DVal::t(&id)]));
    } else if let Some(ids) = &p.template_ids {
        if ids.len() > 200 { return Err(OpError::Invalid("Too many forms".into())); }
        let mut clean = Vec::new();
        for t in ids {
            let row = load_template(&repo, t).await?.ok_or_else(|| OpError::Invalid(format!("Unknown form '{t}'")))?;
            if !clean.contains(&row.id) { clean.push(row.id); }
        }
        let v = if clean.is_empty() { None } else { Some(serde_json::to_string(&clean).unwrap_or_default()) };
        stmts.push(st("UPDATE esign_kiosks SET template_ids_json = ?1 WHERE id = ?2", vec![DVal::ot(v.as_deref()), DVal::t(&id)]));
    }
    if let Some(c) = &p.client_id {
        let c = c.trim();
        if c.len() > 128 || c.chars().any(char::is_control) { return Err(OpError::Invalid("Bad display id".into())); }
        if !c.is_empty() {
            let taken = q(&repo, "SELECT COUNT(*) FROM esign_kiosks WHERE client_id = ?1 AND id <> ?2 AND revoked_at IS NULL", &[DVal::t(c), DVal::t(&id)]).await?;
            if taken.first().and_then(|r| r[0].int()).unwrap_or(0) > 0 { return Err(OpError::Conflict("Another kiosk is already linked to that display".into())); }
        }
        stmts.push(st("UPDATE esign_kiosks SET client_id = ?1 WHERE id = ?2", vec![if c.is_empty() { DVal::Text(None) } else { DVal::t(c) }, DVal::t(&id)]));
    }
    if stmts.is_empty() { return Err(OpError::Invalid("Nothing to change".into())); }
    stmts.push(audit_stmt(&principal.username, "kiosk_updated", None, None, Some(&format!("kiosk:{id}")), None, &json!({"name": p.name, "idle_seconds": p.idle_seconds, "template_ids": p.template_ids, "client_id": p.client_id})));
    tx(&repo, &stmts).await.map_err(|e| tx_err(e, "Kiosk"))?;
    let all = kiosks_handler(State(repo)).await?;
    let k = all.0["kiosks"].as_array().and_then(|l| l.iter().find(|k| k["id"] == json!(id)).cloned()).unwrap_or(Value::Null);
    Ok(Json(k))
}

async fn create_kiosk_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Json(p): Json<KioskPayload>) -> Result<Json<Value>, OpError> {
    let name = clean_text(&p.name, 80, "Kiosk name")?;
    let idle = p.idle_seconds.unwrap_or(DEFAULT_KIOSK_IDLE_SECONDS).clamp(20, 600);
    let id = Uuid::new_v4().to_string();
    let token = random_token();
    let tids = p.template_ids.as_ref().filter(|v| !v.is_empty()).map(|v| serde_json::to_string(v).unwrap_or_default());
    tx(&repo, &[
        st("INSERT INTO esign_kiosks (id, name, token_hash, idle_seconds, template_ids_json, created_at, created_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)", vec![DVal::t(&id), DVal::t(&name), DVal::t(token_hash(&token)), DVal::i(idle), DVal::ot(tids.as_deref()), DVal::t(now()), DVal::t(&principal.username)]),
        audit_stmt(&principal.username, "kiosk_created", None, None, Some(&format!("kiosk:{id}")), None, &json!({"name": name, "idle_seconds": idle})),
    ]).await.map_err(|e| tx_err(e, "Kiosk"))?;
    // The key is only shown once; the server keeps a hash.
    Ok(Json(json!({"id": id, "name": name, "idle_seconds": idle, "key": token, "path": format!("/esign-kiosk.html#k={token}")})))
}

async fn revoke_kiosk_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    let ts = now();
    tx(&repo, &[
        st_expect("UPDATE esign_kiosks SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL", vec![DVal::t(&ts), DVal::t(&id)]),
        st("UPDATE esign_sessions SET ended_at = ?1 WHERE origin = ?2 AND ended_at IS NULL", vec![DVal::t(&ts), DVal::t(format!("kiosk:{id}"))]),
        audit_stmt(&principal.username, "kiosk_revoked", None, None, Some(&format!("kiosk:{id}")), None, &json!({})),
    ]).await.map_err(|e| match e { TxError::Expectation(_) => OpError::NotFound("Kiosk not found or already revoked".into()), TxError::Other(m) => OpError::Internal(m) })?;
    Ok(Json(json!({"revoked": true})))
}

#[derive(Debug, Deserialize, Default)]
pub struct IdentifyPayload { #[serde(default)] pub code: Option<String>, #[serde(default)] pub card: Option<String>, #[serde(default)] pub pin: String }

fn identifier(p: &IdentifyPayload) -> Result<Identifier, Response> {
    match (p.code.as_deref().filter(|s| !s.trim().is_empty()), p.card.as_deref().filter(|s| !s.trim().is_empty())) {
        (Some(c), _) => Ok(Identifier::Code(c.to_string())),
        (None, Some(card)) => Ok(Identifier::Card(card.to_string())),
        _ => Err(deny(StatusCode::BAD_REQUEST, "Enter your employee code")),
    }
}

fn session_json(s: &SessionInfo) -> Value {
    json!({"token": s.token, "signer": {"id": s.signer.id, "name": s.signer.name, "code": s.signer.code}, "idle_seconds": s.idle_seconds, "method": s.method})
}

async fn admin_identify_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, conn: Conn, headers: HeaderMap, Json(p): Json<IdentifyPayload>) -> Response {
    let ip = client_ip(&headers, conn_ref(&conn));
    let origin = admin_origin(&principal);
    if !identify_allowed(&origin) { return deny(StatusCode::TOO_MANY_REQUESTS, "Too many attempts; wait a minute"); }
    let who = match identifier(&p) { Ok(w) => w, Err(r) => return r };
    match identify(&repo, who, &p.pin, &origin, ADMIN_SESSION_IDLE_SECONDS, &ip).await {
        Ok(s) => Json(session_json(&s)).into_response(),
        Err(r) => r,
    }
}

async fn admin_logout_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, headers: HeaderMap) -> Result<Json<Value>, OpError> {
    end_session(&repo, &headers, &admin_origin(&principal)).await?;
    Ok(Json(json!({"signed_out": true})))
}

#[derive(Debug, Deserialize)]
struct ComputePayload { template_id: String, #[serde(default)] values: Value, #[serde(default)] template_version: Option<i64> }

async fn compute_core(repo: &ClientRepository, p: &ComputePayload) -> Response {
    let t = match load_template(repo, &p.template_id).await { Ok(Some(t)) => t, Ok(None) => return deny(StatusCode::NOT_FOUND, "Form not found"), Err(e) => return e.into_response() };
    // Drafts and corrections check against the version they are pinned to.
    let def = match p.template_version.filter(|v| *v != t.version) {
        Some(v) => match template_version(repo, &t.id, v).await { Ok(Some(d)) => d, Ok(None) => return deny(StatusCode::NOT_FOUND, "That form version is missing"), Err(e) => return e.into_response() },
        None => t.def.clone(),
    };
    // A form with several signature steps is first filled by step 1 only.
    match template::compute(&def.for_stage(0), &p.values) {
        Ok(c) => Json(json!({"ok": true, "data": c.data, "mismatches": c.mismatches})).into_response(),
        Err(errors) => (StatusCode::OK, Json(json!({"ok": false, "errors": errors}))).into_response(),
    }
}

async fn compute_handler(State(repo): State<ClientRepository>, Json(p): Json<ComputePayload>) -> Response { compute_core(&repo, &p).await }

async fn admin_sign_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, conn: Conn, headers: HeaderMap, Json(p): Json<SignPayload>) -> Response {
    let origin = admin_origin(&principal);
    let s = match session(&repo, &headers, &origin).await { Ok(s) => s, Err(r) => return r };
    let ip = client_ip(&headers, conn_ref(&conn));
    let ua = user_agent(&headers);
    let ctx = SignContext { origin: &origin, actor: &principal.username, ip: &ip, user_agent: &ua, kiosk_name: None };
    match sign(&repo, &ctx, &s.signer, &s.method, &p, None).await { Ok(v) => Json(v).into_response(), Err(r) => r }
}

async fn admin_revise_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, conn: Conn, headers: HeaderMap, Path(id): Path<String>, Json(p): Json<SignPayload>) -> Response {
    let origin = admin_origin(&principal);
    let s = match session(&repo, &headers, &origin).await { Ok(s) => s, Err(r) => return r };
    let ip = client_ip(&headers, conn_ref(&conn));
    let ua = user_agent(&headers);
    let ctx = SignContext { origin: &origin, actor: &principal.username, ip: &ip, user_agent: &ua, kiosk_name: None };
    match sign(&repo, &ctx, &s.signer, &s.method, &p, Some(&id)).await { Ok(v) => Json(v).into_response(), Err(r) => r }
}

#[derive(Debug, Deserialize, Default)]
pub struct DocQuery {
    #[serde(default)] pub kind: Option<String>,
    #[serde(default)] pub signer: Option<String>,
    #[serde(default)] pub from: Option<String>,
    #[serde(default)] pub to: Option<String>,
    #[serde(default)] pub q: Option<String>,
    #[serde(default)] pub limit: Option<i64>,
    #[serde(default)] pub status: Option<String>,
    #[serde(skip)] pub id: Option<String>,
}

fn bounded(v: &Option<String>, max: usize) -> Result<Option<String>, OpError> {
    match v.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) if s.len() <= max && !s.chars().any(char::is_control) => Ok(Some(s.to_string())),
        _ => Err(OpError::Invalid("Filter value is too long".into())),
    }
}

/// Documents with optional filters. Every filter is a bound parameter.
async fn find_documents(repo: &ClientRepository, f: &DocQuery) -> Result<Vec<Value>, OpError> {
    let mut sql = String::from("SELECT d.id, d.kind, d.title, d.signer_id, s.display_name, s.code, d.current_revision, d.period, d.amount, d.created_at, d.updated_at, d.template_id, d.status, w.next_role FROM esign_documents d JOIN esign_signers s ON s.id = d.signer_id LEFT JOIN esign_workflow w ON w.document_id = d.id WHERE 1 = 1");
    let mut params = Vec::new();
    let mut add = |clause: &str, v: String, params: &mut Vec<DVal>| { params.push(DVal::t(v)); sql.push_str(&clause.replace("?", &format!("?{}", params.len()))); };
    if let Some(k) = bounded(&f.kind, 40)? { add(" AND d.kind = ?", k, &mut params); }
    if let Some(s) = bounded(&f.signer, 64)? { add(" AND d.signer_id = ?", s, &mut params); }
    if let Some(s) = bounded(&f.id, 64)? { add(" AND d.id = ?", s, &mut params); }
    if let Some(s) = bounded(&f.status, 20)? { add(" AND d.status = ?", s, &mut params); }
    if let Some(v) = bounded(&f.from, 10)? { add(" AND d.period >= ?", v, &mut params); }
    if let Some(v) = bounded(&f.to, 10)? { add(" AND d.period <= ?", v, &mut params); }
    if let Some(v) = bounded(&f.q, 80)? { add(" AND LOWER(d.title) LIKE ?", format!("%{}%", v.to_lowercase().replace(['%', '_'], "")), &mut params); }
    let limit = f.limit.unwrap_or(500).clamp(1, 5000);
    sql.push_str(&format!(" ORDER BY d.period DESC, d.updated_at DESC LIMIT {limit}"));
    let rows = q(repo, &sql, &params).await?;
    Ok(rows.iter().map(|r| json!({
        "id": r[0].s(), "kind": r[1].s(), "title": r[2].s(), "signer": {"id": r[3].s(), "name": r[4].s(), "code": r[5].s()},
        "current_revision": r[6].int(), "period": r[7].text(), "amount": r[8].text(), "created_at": r[9].s(), "updated_at": r[10].s(), "template_id": r[11].s(),
        "status": r[12].s(), "next_role": r[13].text(),
    })).collect())
}

async fn documents_handler(State(repo): State<ClientRepository>, Query(f): Query<DocQuery>) -> Result<Json<Value>, OpError> {
    Ok(Json(json!({"documents": find_documents(&repo, &f).await?})))
}

async fn document_detail(repo: &ClientRepository, id: &str) -> Result<Value, OpError> {
    let docs = find_documents(repo, &DocQuery { id: Some(id.to_string()), limit: Some(1), ..Default::default() }).await?;
    let doc = docs.into_iter().find(|d| d["id"] == json!(id)).ok_or_else(|| OpError::NotFound("Document not found".into()))?;
    let revs = q(repo, "SELECT revision, template_version, content_json, content_sha256, pdf_sha256, seal_key, signed_at, origin, reason, client_ip FROM esign_revisions WHERE document_id = ?1 ORDER BY revision DESC", &[DVal::t(id)]).await?;
    let revisions: Vec<Value> = revs.iter().map(|r| {
        let content: Value = serde_json::from_str(&r[2].s()).unwrap_or(Value::Null);
        json!({"revision": r[0].int(), "template_version": r[1].int(), "data": content["data"], "signature_type": content["signature"]["type"], "roles": content["roles"], "role": content["role"], "signer": content["signer"], "identity_method": content["identity_method"], "content_sha256": r[3].s(), "pdf_sha256": r[4].s(), "seal_key": r[5].s(), "signed_at": r[6].s(), "origin": r[7].s(), "reason": r[8].text(), "client_ip": r[9].text()})
    }).collect();
    let tpl_version = revisions.first().and_then(|r| r["template_version"].as_i64()).unwrap_or(1);
    let def = template_version(repo, doc["template_id"].as_str().unwrap_or(""), tpl_version).await?;
    Ok(json!({"document": doc, "revisions": revisions, "definition": def}))
}

async fn document_handler(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    Ok(Json(document_detail(&repo, &id).await?))
}

fn safe_filename(s: &str) -> String {
    let f: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    f.trim_matches('-').chars().take(80).collect()
}

async fn pdf_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path((id, rev)): Path<(String, i64)>) -> Result<Response, OpError> {
    let rows = q(&repo, "SELECT r.pdf_b64, d.title, r.pdf_path FROM esign_revisions r JOIN esign_documents d ON d.id = r.document_id WHERE r.document_id = ?1 AND r.revision = ?2", &[DVal::t(&id), DVal::i(rev)]).await?;
    let r = rows.first().ok_or_else(|| OpError::NotFound("Revision not found".into()))?;
    let bytes = pdfstore::load(r[2].text(), r[0].text()).map_err(OpError::Internal)?;
    audit(&repo, &principal.username, "pdf_downloaded", Some(&id), None, None, None, json!({"revision": rev})).await;
    let name = format!("{}-rev{rev}.pdf", safe_filename(&r[1].s()));
    Ok((
        [(header::CONTENT_TYPE, "application/pdf".to_string()), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")), (header::CACHE_CONTROL, "no-store".to_string()), (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string())],
        bytes,
    ).into_response())
}

async fn verify_stored_handler(State(repo): State<ClientRepository>, Path((id, rev)): Path<(String, i64)>) -> Result<Json<Value>, OpError> {
    Ok(Json(verify_revision(&repo, &id, rev, None).await?))
}

/// Verify an uploaded PDF: find the revision whose stored file hash matches
/// and check the seal. Any byte change means no match.
pub async fn verify_bytes(repo: &ClientRepository, bytes: &[u8]) -> Result<Value, OpError> {
    if bytes.len() < 8 || !bytes.starts_with(b"%PDF-") {
        return Ok(json!({"valid": false, "reason": "This is not a PDF file."}));
    }
    let sha = render::off_async(|| seal::sha256_hex(bytes));
    let rows = q(repo, "SELECT document_id, revision FROM esign_revisions WHERE pdf_sha256 = ?1", &[DVal::t(&sha)]).await?;
    match rows.first() {
        None => Ok(json!({"valid": false, "pdf_sha256": sha, "reason": "No sealed document on this server matches this file exactly. It was changed after signing, re-saved by another program, or signed elsewhere."})),
        Some(r) => verify_revision(repo, &r[0].s(), r[1].int().unwrap_or(1), Some(bytes)).await,
    }
}

async fn verify_upload_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, body: Bytes) -> Result<Json<Value>, OpError> {
    let v = verify_bytes(&repo, &body).await?;
    audit(&repo, &principal.username, "verified", v["document_id"].as_str(), None, None, None, json!({"valid": v["valid"], "pdf_sha256": v["pdf_sha256"]})).await;
    Ok(Json(v))
}

/// Per-person timesheet weeks with totals.
async fn timesheets_handler(State(repo): State<ClientRepository>, Query(f): Query<DocQuery>) -> Result<Json<Value>, OpError> {
    let docs = find_documents(&repo, &DocQuery { kind: Some("timesheet".into()), ..f }).await?;
    let mut people: Vec<Value> = Vec::new();
    for d in docs {
        let sid = d["signer"]["id"].clone();
        let hours: f64 = d["amount"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        let idx = match people.iter().position(|p| p["signer"]["id"] == sid) {
            Some(i) => i,
            None => { people.push(json!({"signer": d["signer"], "weeks": [], "total_hours": 0.0})); people.len() - 1 }
        };
        let p = &mut people[idx];
        let total = p["total_hours"].as_f64().unwrap_or(0.0) + hours;
        p["total_hours"] = json!(expr::round_to(total, 2));
        if let Some(w) = p["weeks"].as_array_mut() { w.push(json!({"document_id": d["id"], "week_start": d["period"], "hours": hours, "revision": d["current_revision"], "title": d["title"]})); }
    }
    Ok(Json(json!({"people": people})))
}

/// CSV export: one line per row of the form's first section (timesheet
/// shifts, requisition items) with the header fields repeated.
async fn export_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Query(f): Query<DocQuery>) -> Result<Response, OpError> {
    use crate::interactive_data::{csv_cell, value_to_cell};
    let kind = bounded(&f.kind, 40)?.ok_or_else(|| OpError::Invalid("Choose what to export (kind=timesheet or kind=requisition)".into()))?;
    let docs = find_documents(&repo, &DocQuery { kind: Some(kind.clone()), limit: Some(5000), ..f }).await?;
    let mut out = String::from("\u{feff}");
    let mut header_done = false;
    let mut count = 0usize;
    for d in &docs {
        let id = d["id"].as_str().unwrap_or("");
        let rev = d["current_revision"].as_i64().unwrap_or(1);
        let rows = q(&repo, "SELECT content_json, template_version, signed_at, content_sha256 FROM esign_revisions WHERE document_id = ?1 AND revision = ?2", &[DVal::t(id), DVal::i(rev)]).await?;
        let Some(r) = rows.first() else { continue };
        let content: Value = serde_json::from_str(&r[0].s()).unwrap_or(Value::Null);
        let Some(def) = template_version(&repo, d["template_id"].as_str().unwrap_or(""), r[1].int().unwrap_or(1)).await? else { continue };
        let section = def.sections.first();
        if !header_done {
            let mut cols: Vec<String> = vec!["document_id".into(), "revision".into(), "signed_at".into(), "employee_code".into(), "employee_name".into()];
            cols.extend(def.fields.iter().map(|f| f.key.clone()));
            cols.extend(def.totals.iter().map(|f| f.key.clone()));
            if let Some(s) = section { cols.push("row".into()); cols.extend(s.columns.iter().map(|c| format!("{}.{}", s.key, c.key))); }
            cols.push("content_sha256".into());
            out.push_str(&cols.iter().map(|c| csv_cell(c)).collect::<Vec<_>>().join(","));
            out.push_str("\r\n");
            header_done = true;
        }
        let fields = &content["data"]["fields"];
        let mut base: Vec<String> = vec![csv_cell(id), rev.to_string(), csv_cell(&r[2].s()), csv_cell(d["signer"]["code"].as_str().unwrap_or("")), csv_cell(d["signer"]["name"].as_str().unwrap_or(""))];
        base.extend(def.fields.iter().map(|f| value_to_cell(fields.get(&f.key))));
        base.extend(def.totals.iter().map(|f| value_to_cell(fields.get(&f.key))));
        let rows_v: Vec<Value> = section.and_then(|s| content["data"]["sections"][&s.key].as_array().cloned()).unwrap_or_default();
        if let Some(s) = section {
            if rows_v.is_empty() {
                let mut line = base.clone();
                line.push(String::new());
                line.extend(s.columns.iter().map(|_| String::new()));
                line.push(r[3].s());
                out.push_str(&line.join(",")); out.push_str("\r\n");
            }
            for (i, row) in rows_v.iter().enumerate() {
                let mut line = base.clone();
                line.push((i + 1).to_string());
                line.extend(s.columns.iter().map(|c| value_to_cell(row.get(&c.key))));
                line.push(r[3].s());
                out.push_str(&line.join(",")); out.push_str("\r\n");
            }
        } else {
            let mut line = base;
            line.push(r[3].s());
            out.push_str(&line.join(",")); out.push_str("\r\n");
        }
        count += 1;
    }
    if !header_done { out.push_str("document_id,revision,signed_at,employee_code,employee_name\r\n"); }
    audit(&repo, &principal.username, "exported", None, None, None, None, json!({"kind": kind, "documents": count})).await;
    let name = format!("esign-{}-{}.csv", safe_filename(&kind), Local::now().format("%Y%m%d-%H%M"));
    Ok(([(header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")), (header::CACHE_CONTROL, "no-store".to_string())], out).into_response())
}

#[derive(Debug, Deserialize)]
struct AuditQuery { #[serde(default)] document: Option<String>, #[serde(default)] limit: Option<i64> }

async fn audit_handler(State(repo): State<ClientRepository>, Query(f): Query<AuditQuery>) -> Result<Json<Value>, OpError> {
    let limit = f.limit.unwrap_or(200).clamp(1, 2000);
    let rows = match bounded(&f.document, 64)? {
        Some(d) => q(&repo, &format!("SELECT at, actor, action, document_id, signer_id, origin, client_ip, detail_json FROM esign_audit WHERE document_id = ?1 ORDER BY at DESC LIMIT {limit}"), &[DVal::t(d)]).await?,
        None => q(&repo, &format!("SELECT at, actor, action, document_id, signer_id, origin, client_ip, detail_json FROM esign_audit ORDER BY at DESC LIMIT {limit}"), &[]).await?,
    };
    Ok(Json(json!({"events": rows.iter().map(|r| json!({"at": r[0].s(), "actor": r[1].text(), "action": r[2].s(), "document_id": r[3].text(), "signer_id": r[4].text(), "origin": r[5].text(), "client_ip": r[6].text(), "detail": r[7].text().and_then(|s| serde_json::from_str::<Value>(&s).ok())})).collect::<Vec<_>>()})))
}

// ── HTTP: kiosk ─────────────────────────────────────────────────────────────

fn kiosk_origin(k: &KioskRow) -> String { format!("kiosk:{}", k.id) }

async fn kiosk_config_handler(State(repo): State<ClientRepository>, headers: HeaderMap) -> Response {
    let k = match kiosk_from_headers(&repo, &headers).await { Ok(k) => k, Err(r) => return r };
    let list = match list_templates(&repo, false).await { Ok(l) => l, Err(e) => return e.into_response() };
    let list: Vec<Value> = list.iter().filter(|t| k.offers(t)).map(template_json).collect();
    Json(json!({"kiosk": {"id": k.id, "name": k.name, "idle_seconds": k.idle_seconds}, "templates": list, "identify": {"code": true, "card": true, "card_note": "Card readers that type the card number (keyboard-wedge) are supported but not tested yet."}})).into_response()
}

async fn kiosk_identify_handler(State(repo): State<ClientRepository>, conn: Conn, headers: HeaderMap, Json(p): Json<IdentifyPayload>) -> Response {
    let k = match kiosk_from_headers(&repo, &headers).await { Ok(k) => k, Err(r) => return r };
    let ip = client_ip(&headers, conn_ref(&conn));
    if !identify_allowed(&kiosk_origin(&k)) || !identify_allowed(&format!("ip:{ip}")) { return deny(StatusCode::TOO_MANY_REQUESTS, "Too many attempts; wait a minute"); }
    let who = match identifier(&p) { Ok(w) => w, Err(r) => return r };
    match identify(&repo, who, &p.pin, &kiosk_origin(&k), k.idle_seconds, &ip).await {
        Ok(s) => Json(session_json(&s)).into_response(),
        Err(r) => r,
    }
}

async fn kiosk_ping_handler(State(repo): State<ClientRepository>, headers: HeaderMap) -> Response {
    let k = match kiosk_from_headers(&repo, &headers).await { Ok(k) => k, Err(r) => return r };
    match session(&repo, &headers, &kiosk_origin(&k)).await {
        Ok(s) => Json(json!({"signed_in": true, "signer": {"name": s.signer.name, "code": s.signer.code}, "idle_seconds": s.idle_seconds})).into_response(),
        Err(r) => r,
    }
}

async fn kiosk_logout_handler(State(repo): State<ClientRepository>, headers: HeaderMap) -> Response {
    let k = match kiosk_from_headers(&repo, &headers).await { Ok(k) => k, Err(r) => return r };
    match end_session(&repo, &headers, &kiosk_origin(&k)).await { Ok(()) => Json(json!({"signed_out": true})).into_response(), Err(e) => e.into_response() }
}

async fn kiosk_compute_handler(State(repo): State<ClientRepository>, headers: HeaderMap, Json(p): Json<ComputePayload>) -> Response {
    if let Err(r) = kiosk_from_headers(&repo, &headers).await { return r; }
    compute_core(&repo, &p).await
}

async fn kiosk_documents_handler(State(repo): State<ClientRepository>, headers: HeaderMap) -> Response {
    let k = match kiosk_from_headers(&repo, &headers).await { Ok(k) => k, Err(r) => return r };
    let s = match session(&repo, &headers, &kiosk_origin(&k)).await { Ok(s) => s, Err(r) => return r };
    match find_documents(&repo, &DocQuery { signer: Some(s.signer.id.clone()), limit: Some(20), ..Default::default() }).await {
        Ok(d) => Json(json!({"documents": d})).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn kiosk_document_handler(State(repo): State<ClientRepository>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let k = match kiosk_from_headers(&repo, &headers).await { Ok(k) => k, Err(r) => return r };
    let s = match session(&repo, &headers, &kiosk_origin(&k)).await { Ok(s) => s, Err(r) => return r };
    match document_detail(&repo, &id).await {
        Ok(d) if d["document"]["signer"]["id"] == json!(s.signer.id) => {
            // The kiosk gets the current values to start a correction, not the audit details.
            let latest = d["revisions"].get(0).cloned().unwrap_or(Value::Null);
            Json(json!({"document": d["document"], "data": latest["data"], "revision": latest["revision"]})).into_response()
        }
        Ok(_) => deny(StatusCode::NOT_FOUND, "Document not found"),
        Err(e) => e.into_response(),
    }
}

async fn kiosk_sign_core(repo: &ClientRepository, conn: Conn, headers: HeaderMap, p: SignPayload, existing: Option<String>) -> Response {
    let k = match kiosk_from_headers(repo, &headers).await { Ok(k) => k, Err(r) => return r };
    let origin = kiosk_origin(&k);
    let s = match session(repo, &headers, &origin).await { Ok(s) => s, Err(r) => return r };
    if let (None, Some(ids), Some(tid)) = (&existing, &k.template_ids, &p.template_id) {
        if !ids.contains(tid) {
            match load_template(repo, tid).await { Ok(Some(t)) if ids.contains(&t.id) || ids.contains(&t.slug) => {}, _ => return deny(StatusCode::FORBIDDEN, "This form is not offered on this kiosk") }
        }
    }
    let ip = client_ip(&headers, conn_ref(&conn));
    let ua = user_agent(&headers);
    let actor = format!("{} via kiosk", s.signer.code);
    let ctx = SignContext { origin: &origin, actor: &actor, ip: &ip, user_agent: &ua, kiosk_name: Some(&k.name) };
    match sign(repo, &ctx, &s.signer, &s.method, &p, existing.as_deref()).await { Ok(v) => Json(v).into_response(), Err(r) => r }
}

async fn kiosk_sign_handler(State(repo): State<ClientRepository>, conn: Conn, headers: HeaderMap, Json(p): Json<SignPayload>) -> Response {
    kiosk_sign_core(&repo, conn, headers, p, None).await
}

async fn kiosk_revise_handler(State(repo): State<ClientRepository>, conn: Conn, headers: HeaderMap, Path(id): Path<String>, Json(p): Json<SignPayload>) -> Response {
    kiosk_sign_core(&repo, conn, headers, p, Some(id)).await
}
