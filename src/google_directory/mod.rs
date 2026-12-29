//! Google Workspace directory sync for kiosk name lookup.
//!
//! This is core server behaviour, not a signed add-on. The staff list is read by
//! the player through an authenticated route and stored in Postgres next to
//! interactive form submissions. A first-party package would only gate that
//! code, and it cannot be installed on an existing server until a release signs
//! it. Settings live on System → Google Workspace.
//!
//! The service-account JSON is encrypted with AES-256-GCM. The wrapping key is
//! a 0600 file created the same way as the token-signing key (`google-directory.key`
//! in the data directory). It is a different file, so rotating the signing key
//! does not make the Google key unreadable. The API never returns the JSON or
//! the OAuth client secret after they are saved.

mod api;
mod client;

use crate::api::ClientRepository;
use crate::interactive_data::{self, q, tx, DVal, FieldError, FieldSpec};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use client::{customer_query, parse_service_account, pull_users, Account, GoogleClient, RawUser};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use api::router;

const ROW: &str = "default";
const DEFAULT_INTERVAL: i64 = 900;
const MIN_INTERVAL: i64 = 60;
const MAX_INTERVAL: i64 = 86_400;
pub const SEARCH_DEFAULT_LIMIT: i64 = 8;
pub const SEARCH_MAX_LIMIT: i64 = 10;
pub const SEARCH_MIN_CHARS: usize = 2;

static SYNC: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Debug)]
struct Settings {
    admin_email: Option<String>,
    customer: Option<String>,
    sync_interval_secs: i64,
    key_ciphertext: Option<String>,
    client_email: Option<String>,
    oauth_client_id: Option<String>,
    oauth_secret_ciphertext: Option<String>,
    oauth_redirect_host: Option<String>,
    last_sync_at: Option<String>,
    last_sync_status: Option<String>,
    last_sync_error: Option<String>,
    last_sync_count: Option<i64>,
    last_test_at: Option<String>,
    last_test_status: Option<String>,
    last_test_error: Option<String>,
    last_test_count: Option<i64>,
}

impl Settings {
    fn empty() -> Self {
        Self {
            admin_email: None,
            customer: None,
            sync_interval_secs: DEFAULT_INTERVAL,
            key_ciphertext: None,
            client_email: None,
            oauth_client_id: None,
            oauth_secret_ciphertext: None,
            oauth_redirect_host: None,
            last_sync_at: None,
            last_sync_status: None,
            last_sync_error: None,
            last_sync_count: None,
            last_test_at: None,
            last_test_status: None,
            last_test_error: None,
            last_test_count: None,
        }
    }

    fn ready(&self) -> bool {
        self.key_ciphertext.as_ref().is_some_and(|s| !s.is_empty())
            && self.admin_email.as_ref().is_some_and(|s| !s.is_empty())
    }

    fn due(&self) -> bool {
        let Some(at) = self.last_sync_at.as_deref() else {
            return true;
        };
        let Ok(then) = chrono::DateTime::parse_from_rfc3339(at) else {
            return true;
        };
        chrono::Utc::now().signed_duration_since(then)
            >= chrono::Duration::seconds(self.sync_interval_secs.max(MIN_INTERVAL))
    }
}

fn opt_text(v: &DVal) -> Option<String> {
    v.text().filter(|s| !s.is_empty())
}

async fn load_settings(repo: &ClientRepository) -> Result<Settings, String> {
    let rows = q(
        repo,
        "SELECT admin_email, customer, sync_interval_secs, key_ciphertext, client_email, oauth_client_id, oauth_secret_ciphertext, oauth_redirect_host, last_sync_at, last_sync_status, last_sync_error, last_sync_count, last_test_at, last_test_status, last_test_error, last_test_count FROM google_directory_settings WHERE id = ?1",
        &[DVal::t(ROW)],
    )
    .await?;
    let Some(r) = rows.first() else {
        return Ok(Settings::empty());
    };
    Ok(Settings {
        admin_email: opt_text(&r[0]),
        customer: opt_text(&r[1]),
        sync_interval_secs: r[2]
            .int()
            .unwrap_or(DEFAULT_INTERVAL)
            .clamp(MIN_INTERVAL, MAX_INTERVAL),
        key_ciphertext: opt_text(&r[3]),
        client_email: opt_text(&r[4]),
        oauth_client_id: opt_text(&r[5]),
        oauth_secret_ciphertext: opt_text(&r[6]),
        oauth_redirect_host: opt_text(&r[7]),
        last_sync_at: opt_text(&r[8]),
        last_sync_status: opt_text(&r[9]),
        last_sync_error: opt_text(&r[10]),
        last_sync_count: r[11].int(),
        last_test_at: opt_text(&r[12]),
        last_test_status: opt_text(&r[13]),
        last_test_error: opt_text(&r[14]),
        last_test_count: r[15].int(),
    })
}

fn public_settings(s: &Settings) -> Value {
    json!({
        "configured": s.ready(),
        "client_email": s.client_email,
        "admin_email": s.admin_email.clone().unwrap_or_default(),
        "customer": s.customer.clone().unwrap_or_default(),
        "sync_interval_secs": s.sync_interval_secs,
        "last_sync_at": s.last_sync_at,
        "last_sync_status": s.last_sync_status,
        "last_sync_error": s.last_sync_error,
        "last_sync_count": s.last_sync_count,
        "last_test_at": s.last_test_at,
        "last_test_status": s.last_test_status,
        "last_test_error": s.last_test_error,
        "last_test_count": s.last_test_count,
        "oauth": {
            "implemented": false,
            "note": "Sign in with Google is not available yet. When it is added, Google requires the redirect to be an HTTPS hostname. A bare IP address is rejected.",
            "client_id": s.oauth_client_id.clone().unwrap_or_default(),
            "client_secret_set": s.oauth_secret_ciphertext.is_some(),
            "redirect_host": s.oauth_redirect_host.clone().unwrap_or_default(),
        }
    })
}

async fn save_settings(repo: &ClientRepository, s: &Settings) -> Result<(), String> {
    let now = interactive_data::now();
    interactive_data::x(
        repo,
        "INSERT INTO google_directory_settings (id, admin_email, customer, sync_interval_secs, key_ciphertext, client_email, oauth_client_id, oauth_secret_ciphertext, oauth_redirect_host, last_sync_at, last_sync_status, last_sync_error, last_sync_count, last_test_at, last_test_status, last_test_error, last_test_count, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18) ON CONFLICT (id) DO UPDATE SET admin_email = EXCLUDED.admin_email, customer = EXCLUDED.customer, sync_interval_secs = EXCLUDED.sync_interval_secs, key_ciphertext = EXCLUDED.key_ciphertext, client_email = EXCLUDED.client_email, oauth_client_id = EXCLUDED.oauth_client_id, oauth_secret_ciphertext = EXCLUDED.oauth_secret_ciphertext, oauth_redirect_host = EXCLUDED.oauth_redirect_host, last_sync_at = EXCLUDED.last_sync_at, last_sync_status = EXCLUDED.last_sync_status, last_sync_error = EXCLUDED.last_sync_error, last_sync_count = EXCLUDED.last_sync_count, last_test_at = EXCLUDED.last_test_at, last_test_status = EXCLUDED.last_test_status, last_test_error = EXCLUDED.last_test_error, last_test_count = EXCLUDED.last_test_count, updated_at = EXCLUDED.updated_at",
        &[
            DVal::t(ROW),
            DVal::ot(s.admin_email.as_deref()),
            DVal::ot(s.customer.as_deref()),
            DVal::i(s.sync_interval_secs),
            DVal::ot(s.key_ciphertext.as_deref()),
            DVal::ot(s.client_email.as_deref()),
            DVal::ot(s.oauth_client_id.as_deref()),
            DVal::ot(s.oauth_secret_ciphertext.as_deref()),
            DVal::ot(s.oauth_redirect_host.as_deref()),
            DVal::ot(s.last_sync_at.as_deref()),
            DVal::ot(s.last_sync_status.as_deref()),
            DVal::ot(s.last_sync_error.as_deref()),
            DVal::oi(s.last_sync_count),
            DVal::ot(s.last_test_at.as_deref()),
            DVal::ot(s.last_test_status.as_deref()),
            DVal::ot(s.last_test_error.as_deref()),
            DVal::oi(s.last_test_count),
            DVal::t(now),
        ],
    )
    .await?;
    Ok(())
}

fn clip_err(message: &str) -> String {
    message.chars().take(500).collect()
}

async fn record_outcome(
    repo: &ClientRepository,
    kind: &str,
    status: &str,
    error: Option<&str>,
    count: Option<i64>,
) -> Result<(), String> {
    let now = interactive_data::now();
    let err = error.map(clip_err);
    let sql = if kind == "test" {
        "UPDATE google_directory_settings SET last_test_at = ?2, last_test_status = ?3, last_test_error = ?4, last_test_count = ?5, updated_at = ?2 WHERE id = ?1"
    } else {
        "UPDATE google_directory_settings SET last_sync_at = ?2, last_sync_status = ?3, last_sync_error = ?4, last_sync_count = ?5, updated_at = ?2 WHERE id = ?1"
    };
    interactive_data::x(
        repo,
        sql,
        &[
            DVal::t(ROW),
            DVal::t(now),
            DVal::t(status),
            DVal::ot(err.as_deref()),
            DVal::oi(count),
        ],
    )
    .await?;
    Ok(())
}

// ── Encryption at rest (AES-256-GCM, same cipher as backup encryption) ──────

fn key_path() -> PathBuf {
    #[cfg(test)]
    {
        static PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        return PATH
            .get_or_init(|| {
                std::env::temp_dir().join(format!("screentra-gdir-test-{}.key", std::process::id()))
            })
            .clone();
    }
    #[cfg(not(test))]
    {
        if let Some(path) = std::env::var("SCREENTRA_DIRECTORY_KEY_FILE")
            .ok()
            .filter(|p| !p.trim().is_empty())
        {
            return PathBuf::from(path);
        }
        crate::addons::data_dir().join("google-directory.key")
    }
}

fn load_wrapping_key() -> Result<[u8; 32], String> {
    let path = key_path();
    if path.exists() {
        return read_wrapping_key(&path);
    }
    create_wrapping_key(&path)
}

fn read_wrapping_key(path: &Path) -> Result<[u8; 32], String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            if meta.permissions().mode() & 0o077 != 0 {
                log::warn!(
                    "google directory key {} was readable by other users; setting mode 0600",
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
        .map_err(|_| "google directory key file is not valid".to_string())?;
    bytes
        .try_into()
        .map_err(|_| "google directory key file is not 32 bytes".to_string())
}

fn create_wrapping_key(path: &Path) -> Result<[u8; 32], String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let mut key = [0u8; 32];
    SystemRandom::new()
        .fill(&mut key)
        .map_err(|_| "could not generate the google directory key".to_string())?;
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

/// `1` || nonce (12) || ciphertext+tag, standard base64.
pub fn seal(plaintext: &str) -> Result<String, String> {
    use base64::engine::general_purpose::STANDARD;
    let key = load_wrapping_key()?;
    let mut nonce_bytes = [0u8; 12];
    SystemRandom::new()
        .fill(&mut nonce_bytes)
        .map_err(|_| "could not generate a nonce".to_string())?;
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let mut body = plaintext.as_bytes().to_vec();
    aead(&key)
        .seal_in_place_append_tag(nonce, Aad::from(b"screentra-gdir-v1"), &mut body)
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
        .open_in_place(nonce, Aad::from(b"screentra-gdir-v1"), &mut body)
        .map_err(|_| {
            "The saved Google key could not be decrypted. Upload the service account JSON again."
                .to_string()
        })?;
    String::from_utf8(plain.to_vec()).map_err(|_| "stored secret is corrupt".to_string())
}

fn open_account(settings: &Settings) -> Result<Account, String> {
    let cipher = settings
        .key_ciphertext
        .as_deref()
        .ok_or("Upload a service account JSON key first")?;
    let text = open_secret(cipher)?;
    parse_service_account(&text)
}

fn google_client(settings: &Settings) -> Result<GoogleClient, String> {
    let admin = settings
        .admin_email
        .clone()
        .filter(|s| !s.is_empty())
        .ok_or("Enter the Workspace admin email to impersonate")?;
    let account = open_account(settings)?;
    let customer = customer_query(settings.customer.as_deref())?;
    Ok(GoogleClient::new(account, admin, customer))
}

async fn store_users(repo: &ClientRepository, users: &[RawUser]) -> Result<(), String> {
    let now = interactive_data::now();
    let mut statements = vec![interactive_data::DStmt {
        sql: "DELETE FROM google_directory_users".into(),
        params: vec![],
        expect_rows: false,
    }];
    for user in users {
        statements.push(interactive_data::DStmt {
            sql: "INSERT INTO google_directory_users (google_id, primary_email, display_name, department, org_unit, synced_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)".into(),
            params: vec![
                DVal::t(&user.id),
                DVal::t(&user.primary_email),
                DVal::t(&user.display_name),
                DVal::ot(user.department.as_deref()),
                DVal::ot(user.org_unit.as_deref()),
                DVal::t(&now),
            ],
            expect_rows: false,
        });
    }
    tx(repo, &statements).await.map_err(|e| match e {
        interactive_data::TxError::Other(m) => m,
        interactive_data::TxError::Expectation(_) => "directory replace conflict".into(),
    })?;
    Ok(())
}

async fn sync_locked(repo: &ClientRepository) -> Result<usize, String> {
    let settings = load_settings(repo).await?;
    let source = google_client(&settings)?;
    match pull_users(&source).await {
        Ok(users) => {
            let count = users.len();
            store_users(repo, &users).await?;
            record_outcome(repo, "sync", "ok", None, Some(count as i64)).await?;
            Ok(count)
        }
        Err(error) => {
            let _ = record_outcome(repo, "sync", "error", Some(&error.message), None).await;
            Err(error.message)
        }
    }
}

async fn test_locked(repo: &ClientRepository) -> Result<usize, String> {
    let settings = load_settings(repo).await?;
    let source = google_client(&settings)?;
    match pull_users(&source).await {
        Ok(users) => {
            let count = users.len();
            record_outcome(repo, "test", "ok", None, Some(count as i64)).await?;
            Ok(count)
        }
        Err(error) => {
            let _ = record_outcome(repo, "test", "error", Some(&error.message), None).await;
            Err(error.message)
        }
    }
}

pub async fn sync_now(repo: &ClientRepository) -> Result<usize, String> {
    let _guard = SYNC.lock().await;
    sync_locked(repo).await
}

pub async fn test_connection(repo: &ClientRepository) -> Result<usize, String> {
    let _guard = SYNC.lock().await;
    test_locked(repo).await
}

/// Background sync. Idle until a key and an admin email are saved. Failures wait
/// for the configured interval instead of retrying in a tight loop.
pub fn spawn(repo: ClientRepository) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            if crate::maintenance::writes_paused() {
                continue;
            }
            let Some(result) = crate::advisory_lock::try_with_job_lock_for_repo(
                &repo,
                crate::advisory_lock::JOB_DIRECTORY_SYNC,
                || maybe_sync(&repo),
            )
            .await
            else {
                continue;
            };
            match result {
                Ok(Some(n)) => log::info!("google directory sync: {n} people"),
                Ok(None) => {}
                Err(error) => log::warn!("google directory sync: {error}"),
            }
        }
    });
}

async fn maybe_sync(repo: &ClientRepository) -> Result<Option<usize>, String> {
    let settings = load_settings(repo).await?;
    if !settings.ready() || !settings.due() {
        return Ok(None);
    }
    let Ok(_guard) = SYNC.try_lock() else {
        return Ok(None);
    };
    sync_locked(repo).await.map(Some)
}

// ── Typeahead and submission checks ─────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct Person {
    pub name: String,
    pub email: String,
    pub department: Option<String>,
}

fn like_pattern(query: &str) -> String {
    let mut out = String::from('%');
    for c in query.chars() {
        if c == '\\' || c == '%' || c == '_' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

fn org_like(org_unit: &str) -> String {
    let mut out = String::new();
    for c in org_unit.chars() {
        if c == '\\' || c == '%' || c == '_' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('/');
    out.push('%');
    out
}

fn filter_clause() -> &'static str {
    " AND (?2 = '' OR lower(coalesce(department, '')) = lower(?2)) AND (?3 = '' OR org_unit = ?3 OR org_unit ILIKE ?4 ESCAPE '\\')"
}

fn normalize_org(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() || s.starts_with('/') {
        s.to_string()
    } else {
        format!("/{s}")
    }
}

pub async fn search_people(
    repo: &ClientRepository,
    query: &str,
    department: &str,
    org_unit: &str,
    limit: i64,
) -> Result<Vec<Person>, String> {
    let pattern = like_pattern(query);
    let org = normalize_org(org_unit);
    let rows = q(
        repo,
        &format!(
            "SELECT display_name, primary_email, department FROM google_directory_users WHERE (display_name ILIKE ?1 ESCAPE '\\' OR primary_email ILIKE ?1 ESCAPE '\\'){filter} ORDER BY lower(display_name), lower(primary_email) LIMIT ?5",
            filter = filter_clause()
        ),
        &[DVal::t(&pattern), DVal::t(department.trim()), DVal::t(&org), DVal::t(org_like(&org)), DVal::i(limit.clamp(1, SEARCH_MAX_LIMIT))],
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Person {
            name: r[0].s(),
            email: r[1].s(),
            department: opt_text(&r[2]),
        })
        .collect())
}

async fn people_named(
    repo: &ClientRepository,
    name: &str,
    email: Option<&str>,
    department: &str,
    org_unit: &str,
) -> Result<Vec<Person>, String> {
    let org = normalize_org(org_unit);
    let rows = if let Some(email) = email {
        q(
            repo,
            &format!("SELECT display_name, primary_email, department FROM google_directory_users WHERE lower(primary_email) = lower(?1){filter}", filter = filter_clause()),
            &[DVal::t(email), DVal::t(department.trim()), DVal::t(&org), DVal::t(org_like(&org))],
        )
        .await?
    } else {
        q(
            repo,
            &format!("SELECT display_name, primary_email, department FROM google_directory_users WHERE lower(display_name) = lower(?1){filter} ORDER BY lower(primary_email)", filter = filter_clause()),
            &[DVal::t(name), DVal::t(department.trim()), DVal::t(&org), DVal::t(org_like(&org))],
        )
        .await?
    };
    Ok(rows
        .into_iter()
        .map(|r| Person {
            name: r[0].s(),
            email: r[1].s(),
            department: opt_text(&r[2]),
        })
        .collect())
}

/// Directory lookup runs for "directory" and "both". "open" is today's sign-ins only.
/// A box whose source is a table on this server is not checked against Google.
fn uses_directory_source(field: &FieldSpec) -> bool {
    if matches!(
        field.config.get("source_kind").and_then(Value::as_str),
        Some("directory_table" | "signins")
    ) {
        return false;
    }
    !matches!(
        field.config.get("sources").and_then(Value::as_str).unwrap_or("directory"),
        "open"
    )
}

fn field_filter(field: &FieldSpec, key: &str) -> String {
    field
        .config
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

fn submitted_parts(value: &Value) -> Option<(String, Option<String>)> {
    match value {
        Value::String(s) => {
            let name = s.trim().to_string();
            if name.is_empty() {
                None
            } else {
                Some((name, None))
            }
        }
        Value::Object(m) => {
            let name = m
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let email = m
                .get("email")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if name.is_empty() && email.is_none() {
                None
            } else {
                Some((name, email))
            }
        }
        _ => None,
    }
}

/// Replace directory-person values with the canonical directory record.
/// Unknown names are rejected. Email is stored only when the field asks for it.
/// Fields whose suggestion source is only today's open entries are stored as submitted
/// and do not require a Google sync.
pub async fn resolve_directory_fields(
    repo: &ClientRepository,
    fields: &[FieldSpec],
    values: &Map<String, Value>,
) -> Result<Map<String, Value>, Vec<FieldError>> {
    let mut out = values.clone();
    let mut errors = Vec::new();
    let directory_fields: Vec<&FieldSpec> = fields
        .iter()
        .filter(|f| f.visible() && f.field_type == "directory_person" && uses_directory_source(f))
        .collect();
    if directory_fields.is_empty() {
        return Ok(out);
    }
    let count = q(repo, "SELECT COUNT(*) FROM google_directory_users", &[])
        .await
        .map_err(|e| {
            log::error!("google directory lookup failed: {e}");
            vec![FieldError {
                key: directory_fields[0].key.clone(),
                label: directory_fields[0].label.clone(),
                message: "The staff directory is not available right now".into(),
            }]
        })?;
    let synced = count.first().and_then(|r| r[0].int()).unwrap_or(0) > 0;
    for field in directory_fields {
        let raw = out.get(&field.key).cloned().unwrap_or(Value::Null);
        let Some((name, email)) = submitted_parts(&raw) else {
            continue;
        };
        if !synced {
            errors.push(FieldError {
                key: field.key.clone(),
                label: field.label.clone(),
                message: "The staff directory has not been synced yet".into(),
            });
            continue;
        }
        let department = field_filter(field, "department");
        let org_unit = field_filter(field, "org_unit");
        let include_email = field
            .config
            .get("include_email")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let found = people_named(repo, &name, email.as_deref(), &department, &org_unit)
            .await
            .map_err(|e| {
                log::error!("google directory lookup failed: {e}");
                vec![FieldError {
                    key: field.key.clone(),
                    label: field.label.clone(),
                    message: "The staff directory is not available right now".into(),
                }]
            })?;
        // Email lookup misses fall through to the typed name when no email was a unique key.
        let found = if found.is_empty() && email.is_some() {
            people_named(repo, &name, None, &department, &org_unit)
                .await
                .map_err(|e| {
                    log::error!("google directory lookup failed: {e}");
                    vec![FieldError {
                        key: field.key.clone(),
                        label: field.label.clone(),
                        message: "The staff directory is not available right now".into(),
                    }]
                })?
        } else {
            found
        };
        if found.is_empty() {
            errors.push(FieldError {
                key: field.key.clone(),
                label: field.label.clone(),
                message: "That name is not in the staff directory".into(),
            });
            continue;
        }
        let chosen = if let Some(email) = email.as_deref() {
            found
                .iter()
                .find(|p| p.email.eq_ignore_ascii_case(email))
                .cloned()
        } else if found.len() == 1 || !include_email {
            found.first().cloned()
        } else {
            None
        };
        let Some(person) = chosen else {
            errors.push(FieldError {
                key: field.key.clone(),
                label: field.label.clone(),
                message: "Several people share that name. Pick one from the list.".into(),
            });
            continue;
        };
        if include_email {
            out.insert(
                field.key.clone(),
                json!({"name": person.name, "email": person.email}),
            );
        } else {
            out.insert(field.key.clone(), json!(person.name));
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

pub fn valid_admin_email(value: &str) -> bool {
    let value = value.trim();
    value.len() <= 254
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
        && value.matches('@').count() == 1
        && {
            let (local, domain) = value.split_once('@').unwrap_or(("", ""));
            !local.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
        }
}

/// OAuth redirect host. Empty is allowed (the feature is not wired up). A bare
/// IP is refused because Google will not accept it as a redirect.
pub fn check_redirect_host(value: &str) -> Result<(), String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(());
    }
    if value.len() > 253
        || value.contains("://")
        || value.contains('/')
        || value.contains(':')
        || value.contains(' ')
    {
        return Err("Enter only the DNS hostname, for example lobby.example.com".into());
    }
    if is_ipv4(value) {
        return Err("Google will not accept a bare IP address as an OAuth redirect. Use a DNS hostname with HTTPS.".into());
    }
    let ok = value.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    }) && value.contains('.');
    if !ok {
        return Err("That redirect hostname is not a DNS name. Google requires HTTPS on a hostname, not a bare IP.".into());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fills {
    pub email: bool,
    pub department: bool,
}

#[derive(Clone, Debug)]
pub struct Suggestion {
    pub name: String,
    pub source: &'static str,
    pub email: Option<String>,
    pub department: Option<String>,
    pub record_id: Option<String>,
}

impl Suggestion {
    /// Only attributes the published form actually maps are present.
    pub fn to_json(&self, fills: Fills) -> Value {
        let mut value = json!({"name": self.name, "source": self.source});
        if fills.email {
            if let Some(email) = &self.email {
                value["email"] = json!(email);
            }
        }
        if fills.department {
            if let Some(department) = &self.department {
                value["department"] = json!(department);
            }
        }
        if self.source == "open" {
            if let Some(id) = &self.record_id {
                value["record_id"] = json!(id);
            }
        }
        value
    }
}

#[derive(Clone, Debug)]
pub struct LookupPolicy {
    pub sources: String,
    pub fills: Fills,
    pub department: String,
    pub org_unit: String,
    pub min_chars: usize,
    pub open_table_id: Option<String>,
    pub open_name_key: String,
    #[allow(dead_code)]
    pub close_open: bool,
    #[allow(dead_code)]
    pub include_email: bool,
    /// Set when the published box searches a data table instead of Google.
    pub table: Option<crate::interactive_data::TableLookup>,
}

impl LookupPolicy {
    fn directory(&self) -> bool {
        self.sources == "directory" || self.sources == "both"
    }
    fn open(&self) -> bool {
        self.sources == "open" || self.sources == "both"
    }
}

fn cfg_str<'a>(config: &'a Value, key: &str) -> &'a str {
    config.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

/// What a published form is allowed to learn. Widget props and field config
/// are both read; a name-only form asks for neither email nor department.
pub fn policy_from_snapshot(snapshot: &Value, field_key: Option<&str>) -> LookupPolicy {
    if let Some(cfg) = crate::interactive_data::table_source_config(snapshot, field_key) {
        let min = cfg
            .get("min_chars")
            .and_then(|n| n.as_u64().or_else(|| n.as_str().and_then(|s| s.parse().ok())))
            .unwrap_or(2)
            .clamp(2, 3) as usize;
        return LookupPolicy {
            sources: "table".into(),
            fills: Fills { email: false, department: false },
            department: String::new(),
            org_unit: String::new(),
            min_chars: min,
            open_table_id: None,
            open_name_key: String::new(),
            close_open: false,
            include_email: false,
            table: Some(crate::interactive_data::lookup_from(&cfg)),
        };
    }
    let fields = snapshot
        .get("data_capture")
        .and_then(|c| c.get("fields"))
        .and_then(Value::as_array);
    let widgets = snapshot.get("widgets").and_then(Value::as_array);
    let mut directory: Option<&Value> = None;
    let mut fills = Fills {
        email: false,
        department: false,
    };
    if let Some(fields) = fields {
        for field in fields {
            let key = field.get("key").and_then(Value::as_str).unwrap_or("");
            let kind = field.get("type").and_then(Value::as_str).unwrap_or("");
            let config = field.get("config").cloned().unwrap_or_else(|| json!({}));
            if kind == "directory_person"
                && directory.is_none()
                && (field_key.is_none() || field_key == Some(key))
            {
                directory = Some(field);
            }
            match config.get("fill_from").and_then(Value::as_str) {
                Some("email") => fills.email = true,
                Some("department") => fills.department = true,
                _ => {}
            }
            let _ = config;
        }
    }
    if let Some(widgets) = widgets {
        for widget in widgets {
            let props = widget.get("props").cloned().unwrap_or_else(|| json!({}));
            let bound = props.get("data_field_id").and_then(Value::as_str);
            let kind = widget
                .get("widget_type")
                .or_else(|| widget.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if kind == "directory-person"
                && directory.is_none()
                && (field_key.is_none() || field_key == bound)
            {
                directory = Some(widget);
            }
            match props.get("fill_from").and_then(Value::as_str) {
                Some("email") => fills.email = true,
                Some("department") => fills.department = true,
                _ => {}
            }
        }
    }
    let config = directory
        .and_then(|d| d.get("config").or_else(|| d.get("props")))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let include_email = config
        .get("include_email")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if include_email {
        fills.email = true;
    }
    let sources = config
        .get("sources")
        .and_then(Value::as_str)
        .unwrap_or("directory");
    let sources = if matches!(sources, "open" | "both") {
        sources
    } else {
        "directory"
    }
    .to_string();
    let min = config
        .get("min_chars")
        .and_then(Value::as_u64)
        .unwrap_or(2)
        .clamp(2, 3) as usize;
    let open_table = cfg_str(&config, "open_table_id");
    let table = snapshot
        .get("data_capture")
        .and_then(|c| c.get("table_id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let open_table_id = if !open_table.is_empty() {
        Some(open_table.to_string())
    } else if !table.is_empty() {
        Some(table.to_string())
    } else {
        None
    };
    LookupPolicy {
        sources,
        fills,
        department: cfg_str(&config, "department").to_string(),
        org_unit: cfg_str(&config, "org_unit").to_string(),
        min_chars: min,
        open_table_id,
        open_name_key: cfg_str(&config, "open_name_key").to_string(),
        close_open: config
            .get("close_open")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        include_email,
        table: None,
    }
}

pub async fn suggest(
    repo: &ClientRepository,
    policy: &LookupPolicy,
    query: &str,
    limit: i64,
) -> Result<Vec<Suggestion>, String> {
    let limit = limit.clamp(1, SEARCH_MAX_LIMIT);
    let mut out = Vec::new();
    if policy.directory() {
        for person in
            search_people(repo, query, &policy.department, &policy.org_unit, limit).await?
        {
            out.push(Suggestion {
                name: person.name,
                source: "directory",
                email: Some(person.email),
                department: person.department,
                record_id: None,
            });
        }
    }
    let open = if policy.open() {
        if let Some(table_id) = policy.open_table_id.as_deref() {
            search_open_entries(repo, table_id, &policy.open_name_key, query, limit).await?
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    Ok(mix_suggestions(out, open, limit as usize))
}

fn mix_suggestions(
    mut directory: Vec<Suggestion>,
    mut open: Vec<Suggestion>,
    limit: usize,
) -> Vec<Suggestion> {
    if open.is_empty() {
        directory.truncate(limit);
        return directory;
    }
    if directory.is_empty() {
        open.truncate(limit);
        return open;
    }
    let mut mixed = Vec::new();
    while mixed.len() < limit && (!directory.is_empty() || !open.is_empty()) {
        if !directory.is_empty() {
            mixed.push(directory.remove(0));
        }
        if mixed.len() >= limit {
            break;
        }
        if !open.is_empty() {
            mixed.push(open.remove(0));
        }
    }
    mixed
}

fn value_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            }
        }
        Value::Object(map) => map
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        _ => None,
    }
}

fn local_day_bounds() -> (String, String) {
    let local = chrono::Local::now();
    let start = local
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|t| t.and_local_timezone(local.timezone()).earliest())
        .unwrap_or(local);
    let end_day = local.date_naive().succ_opt().unwrap_or(local.date_naive());
    let end = end_day
        .and_hms_opt(0, 0, 0)
        .and_then(|t| t.and_local_timezone(local.timezone()).earliest())
        .unwrap_or(start);
    (
        start.with_timezone(&chrono::Utc).to_rfc3339(),
        end.with_timezone(&chrono::Utc).to_rfc3339(),
    )
}

async fn search_open_entries(
    repo: &ClientRepository,
    table_id: &str,
    name_key: &str,
    query: &str,
    limit: i64,
) -> Result<Vec<Suggestion>, String> {
    let (start, end) = local_day_bounds();
    let rows = q(
        repo,
        "SELECT id, values_json FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL AND closed_at IS NULL AND collected_at >= ?2 AND collected_at < ?3 ORDER BY collected_at DESC LIMIT 500",
        &[DVal::t(table_id), DVal::t(&start), DVal::t(&end)],
    )
    .await?;
    let fields = crate::interactive_data::load_fields(repo, table_id)
        .await
        .unwrap_or_default();
    let needle = query.to_lowercase();
    let mut out = Vec::new();
    for row in rows {
        let Some(values) = row[1]
            .text()
            .and_then(|s| serde_json::from_str::<Map<String, Value>>(&s).ok())
        else {
            continue;
        };
        let name = open_name(&values, name_key, &fields);
        let Some(name) = name else { continue };
        if !name.to_lowercase().contains(&needle) {
            continue;
        }
        out.push(Suggestion {
            name,
            source: "open",
            email: field_attr(&values, &fields, "email"),
            department: field_attr(&values, &fields, "department"),
            record_id: Some(row[0].s()),
        });
        if out.len() as i64 >= limit {
            break;
        }
    }
    Ok(out)
}

fn open_name(values: &Map<String, Value>, name_key: &str, fields: &[FieldSpec]) -> Option<String> {
    if !name_key.is_empty() {
        return values.get(name_key).and_then(value_text);
    }
    if let Some(field) = fields
        .iter()
        .find(|f| f.visible() && f.field_type == "directory_person")
    {
        if let Some(name) = values.get(&field.key).and_then(value_text) {
            return Some(name);
        }
    }
    fields
        .iter()
        .find(|f| f.visible() && f.field_type == "text")
        .and_then(|f| values.get(&f.key).and_then(value_text))
}

fn field_attr(values: &Map<String, Value>, fields: &[FieldSpec], attr: &str) -> Option<String> {
    let field = match attr {
        "email" => fields
            .iter()
            .find(|f| f.visible() && f.field_type == "email"),
        "department" => fields.iter().find(|f| {
            f.visible() && (f.key == "department" || f.label.eq_ignore_ascii_case("department"))
        }),
        _ => None,
    }?;
    values.get(&field.key).and_then(value_text)
}

/// Close a sign-in from today when the published directory field asked for it
/// and the submitted name is that entry's name.
pub async fn close_open_entry(
    repo: &ClientRepository,
    fields: &[FieldSpec],
    capture_table: &str,
    record_id: &str,
    submitted: &Map<String, Value>,
) -> Result<bool, String> {
    let Some(field) = fields
        .iter()
        .find(|f| f.visible() && f.field_type == "directory_person")
    else {
        return Ok(false);
    };
    if !field
        .config
        .get("close_open")
        .and_then(Value::as_bool)
        .unwrap_or(true)
    {
        return Ok(false);
    }
    let sources = field
        .config
        .get("sources")
        .and_then(Value::as_str)
        .unwrap_or("directory");
    if !matches!(sources, "open" | "both") {
        return Ok(false);
    }
    let table = field
        .config
        .get("open_table_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(capture_table);
    let name_key = field
        .config
        .get("open_name_key")
        .and_then(Value::as_str)
        .unwrap_or("");
    let submitted_name = submitted
        .get(&field.key)
        .and_then(value_text)
        .unwrap_or_default();
    if submitted_name.is_empty() {
        return Ok(false);
    }
    let rows = q(repo, "SELECT values_json, closed_at, deleted_at, collected_at FROM data_records WHERE id = ?1 AND table_id = ?2", &[DVal::t(record_id), DVal::t(table)]).await?;
    let Some(row) = rows.first() else {
        return Ok(false);
    };
    if row[1].text().is_some() || row[2].text().is_some() {
        return Ok(false);
    }
    let (start, end) = local_day_bounds();
    let collected = row[3].s();
    if collected < start || collected >= end {
        return Ok(false);
    }
    let values = row[0]
        .text()
        .and_then(|s| serde_json::from_str::<Map<String, Value>>(&s).ok())
        .unwrap_or_default();
    let linked = crate::interactive_data::load_fields(repo, table)
        .await
        .unwrap_or_default();
    let record_name = open_name(&values, name_key, &linked).unwrap_or_default();
    if !record_name.eq_ignore_ascii_case(&submitted_name) {
        return Ok(false);
    }
    interactive_data::x(
        repo,
        "UPDATE data_records SET closed_at = ?1 WHERE id = ?2 AND closed_at IS NULL",
        &[DVal::t(interactive_data::now()), DVal::t(record_id)],
    )
    .await?;
    Ok(true)
}

#[cfg(test)]
mod tests;

fn is_ipv4(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| p.parse::<u8>().is_ok() && !(p.len() > 1 && p.starts_with('0')))
}

#[cfg(test)]
fn wrapping_key_mode_is_private() -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(key_path())
            .map(|m| m.permissions().mode())
            .unwrap_or(0);
        return mode & 0o077 == 0;
    }
    #[cfg(not(unix))]
    true
}
