// HMAC-signed token + session cookie auth for the signage admin UI.
use crate::records::UserRecord;
use crate::postgres::PostgresStore;
use crate::rate_limit::{Decision, RateLimiter, POLICY_AUTH_LOGIN, POLICY_AUTH_LOGIN_IP};
use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use rand_core::OsRng;
use axum::{
    extract::{Extension, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Redirect, Response},
    Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use url::Url;

type HmacSha256 = Hmac<Sha256>;

const MAX_SIGNED_TOKEN_BYTES: usize = 16 * 1024;
const MAX_SIGNED_PAYLOAD_BYTES: usize = 8 * 1024;
const PLAYER_CAPABILITY_TTL_SECS: u64 = 3600;
#[derive(Clone)]
pub struct AuthState {
    /// Signs every new token (random, from `crate::signing_key`).
    key: Vec<u8>,
    /// Also accepted when verifying: the previous or legacy password-derived key during the
    /// migration grace period (see `crate::signing_key`).
    accepted_keys: Arc<Vec<Vec<u8>>>,
    ttl: Duration,
    revoked: Arc<RwLock<HashSet<String>>>,
    login_limiter: Arc<RateLimiter>,
    repository: Arc<Mutex<Option<AuthRepository>>>,
}

#[derive(Clone)]
pub struct AuthAppState {
    pub auth: AuthState,
    pub repository: AuthRepository,
}

/// Authentication repository (PostgreSQL).
#[derive(Clone)]
pub enum AuthRepository {
    Postgres(Arc<PostgresStore>),
}

impl AuthRepository {
    pub(crate) fn postgres_store(&self) -> Arc<PostgresStore> {
        match self {
            Self::Postgres(db) => db.clone(),
        }
    }

    async fn find_active_user_credentials(
        &self,
        username: &str,
    ) -> Result<Option<(String, String, String)>, String> {
        match self {
            Self::Postgres(db) => db.find_active_user_credentials(username).await,
        }
    }

    async fn record_user_login(&self, username: &str, now: &str) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.record_user_login(username, now).await,
        }
    }

    async fn get_user_account(
        &self,
        username: &str,
    ) -> Result<Option<(String, String, String, bool, Option<String>)>, String> {
        match self {
            Self::Postgres(db) => db.get_user_account(username).await,
        }
    }

    async fn get_active_password_hash(&self, username: &str) -> Result<Option<String>, String> {
        match self {
            Self::Postgres(db) => db.get_active_password_hash(username).await,
        }
    }

    async fn update_user_password(
        &self,
        username: &str,
        password_hash: &str,
        now: &str,
    ) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.update_user_password(username, password_hash, now).await,
        }
    }

    async fn clear_google_binding(&self, username: &str, now: &str) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.clear_google_binding(username, now).await,
        }
    }

    async fn bind_google_account(
        &self,
        username: &str,
        google_sub: &str,
        google_email: &str,
        now: &str,
    ) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => {
                db.bind_google_account(username, google_sub, google_email, now)
                    .await
            }
        }
    }

    async fn find_active_google_user(
        &self,
        google_sub: &str,
    ) -> Result<Option<(String, String)>, String> {
        match self {
            Self::Postgres(db) => db.find_active_google_user(google_sub).await,
        }
    }

    async fn revoke_session(&self, token: &str) -> Result<u64, String> {
        match self {
            Self::Postgres(db) => db.revoke_session(token).await,
        }
    }

    pub(crate) async fn session_principal(
        &self,
        token: &str,
    ) -> Result<Option<(String, Option<String>, Option<bool>)>, String> {
        match self {
            Self::Postgres(db) => db.session_principal(token).await,
        }
    }

    pub(crate) async fn create_session(
        &self,
        token: &str,
        username: &str,
        expires_at: i64,
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.create_session(token, username, expires_at).await,
        }
    }

    pub(crate) async fn purge_expired_sessions(&self) -> Result<u64, String> {
        match self {
            Self::Postgres(db) => db.purge_expired_sessions().await,
        }
    }

    pub(crate) async fn list_users(&self) -> Result<Vec<UserRecord>, String> {
        match self {
            Self::Postgres(db) => db.list_users().await,
        }
    }

    pub(crate) async fn get_user(&self, id: &str) -> Result<Option<UserRecord>, String> {
        match self {
            Self::Postgres(db) => db.get_user(id).await,
        }
    }

    pub(crate) async fn count_active_admins(&self) -> Result<i64, String> {
        match self {
            Self::Postgres(db) => db.count_active_admins().await,
        }
    }

    pub(crate) async fn record_audit_event(
        &self,
        actor: &str,
        role: &str,
        event_type: &str,
        target: &str,
        outcome: &str,
        detail: &str,
        occurred_at: &str,
    ) -> Result<i64, String> {
        match self {
            Self::Postgres(db) => db
                .record_audit_event(
                    Some(actor),
                    Some(role),
                    event_type,
                    Some(target),
                    outcome,
                    Some(detail),
                    occurred_at,
                )
                .await,
        }
    }

    pub(crate) async fn create_user(
        &self,
        id: &str,
        username: &str,
        display_name: &str,
        role: &str,
        password_hash: &str,
        active: bool,
        now: &str,
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.create_user(id, username, display_name, role, password_hash, active, now).await,
        }
    }

    pub(crate) async fn create_initial_admin(
        &self,
        id: &str,
        username: &str,
        display_name: &str,
        password_hash: &str,
        now: &str,
    ) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db
                .create_initial_admin(id, username, display_name, password_hash, now)
                .await,
        }
    }

    pub(crate) async fn update_user(
        &self,
        id: &str,
        username: &str,
        display_name: &str,
        role: &str,
        password_hash: Option<&str>,
        active: bool,
        now: &str,
    ) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.update_user(id, username, display_name, role, password_hash, active, now).await,
        }
    }

    pub(crate) async fn delete_user_record(&self, id: &str) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.delete_user_record(id).await,
        }
    }

    pub(crate) async fn list_user_scopes(
        &self,
        username: &str,
    ) -> Result<Vec<crate::scope::UserScope>, String> {
        match self {
            Self::Postgres(db) => db.list_user_scopes(username).await,
        }
    }

    pub(crate) async fn list_all_user_scopes(
        &self,
    ) -> Result<Vec<(String, crate::scope::UserScope)>, String> {
        match self {
            Self::Postgres(db) => db.list_all_user_scopes().await,
        }
    }

    pub(crate) async fn replace_user_scopes(
        &self,
        username: &str,
        scopes: &[crate::scope::UserScope],
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.replace_user_scopes(username, scopes).await,
        }
    }
}

impl AuthState {
    /// Bootstraps AuthState from env — no DB access needed yet.
    pub fn from_env() -> Self {
        let allow_default = matches!(
            std::env::var("SIGNAGE_ALLOW_DEFAULT_PASSWORD")
                .ok()
                .as_deref(),
            Some("1") | Some("true") | Some("yes")
        );
        let configured_hash = std::env::var("SIGNAGE_ADMIN_PASSWORD_HASH")
            .ok()
            .filter(|value| !value.trim().is_empty());
        let configured_password = std::env::var("SIGNAGE_ADMIN_PASSWORD")
            .ok()
            .filter(|value| !value.is_empty());
        let hash_set = configured_hash.is_some();
        let pw_set = configured_password.is_some();
        if !hash_set && !pw_set && !allow_default {
            eprintln!(
                "FATAL: no admin password configured. Set SIGNAGE_ADMIN_PASSWORD or \
                 SIGNAGE_ADMIN_PASSWORD_HASH, or pass SIGNAGE_ALLOW_DEFAULT_PASSWORD=1 to \
                 boot with the legacy default (NOT RECOMMENDED for any non-dev deployment)."
            );
            std::process::exit(2);
        }
        let raw = configured_password.unwrap_or_else(|| "admin".to_string());
        let key_input = configured_hash.unwrap_or_else(|| {
            let mut h = Sha256::new();
            h.update(raw.as_bytes());
            format!("{:x}", h.finalize())
        });
        // Loud warning when the literal "admin" password is in use.
        if !hash_set && raw == "admin" {
            eprintln!(
                "WARNING: SIGNAGE_ADMIN_PASSWORD is the literal 'admin'. This is the \
                 default for development only. Set a strong password before any non-dev \
                 deployment."
            );
        }
        // The pre-0.1.14 key, derived from the admin password. Only ever used to verify tokens
        // issued before the upgrade, during the migration grace period.
        let mut mac =
            HmacSha256::new_from_slice(key_input.as_bytes()).expect("HMAC accepts any key length");
        mac.update(b"ripley-signage/v1");
        let legacy_key = mac.finalize().into_bytes().to_vec();
        let keys = crate::signing_key::load(legacy_key);
        log::info!(
            "auth: token-signing key from {} ({} older key(s) accepted during migration)",
            keys.source,
            keys.accepted.len()
        );
        let ttl = std::env::var("SIGNAGE_SESSION_TTL_SECONDS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(15 * 60); // default 15 minutes
        AuthState {
            key: keys.current,
            accepted_keys: Arc::new(keys.accepted),
            ttl: Duration::from_secs(ttl),
            revoked: Arc::new(RwLock::new(HashSet::new())),
            login_limiter: Arc::new(RateLimiter::new()),
            repository: Arc::new(Mutex::new(None)),
        }
    }

    pub fn load_from_repository(&self, repository: AuthRepository) {
        let mut guard = self.repository.lock().unwrap();
        *guard = Some(repository);
    }

    fn repository(&self) -> Option<AuthRepository> {
        self.repository.lock().unwrap().clone()
    }

    pub fn login_limiter(&self) -> Arc<RateLimiter> {
        self.login_limiter.clone()
    }

    pub fn ttl_seconds(&self) -> u64 {
        self.ttl.as_secs()
    }

    pub fn issue_for(&self, username: &str, role: &str) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs();
        let exp = now + self.ttl.as_secs();
        let payload = serde_json::json!({ "sub": username, "role": role, "exp": exp, "iat": now })
            .to_string();
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC accepts any key length");
        mac.update(payload.as_bytes());
        let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        let body = URL_SAFE_NO_PAD.encode(payload.as_bytes());
        format!("{}.{}", body, sig)
    }

    /// Issue a short-lived, client-scoped capability for the browser player.
    /// It contains no client credential and is only useful for the named client.
    pub fn issue_player_capability(&self, client_id: &str, display_index: i64) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs();
        let payload = serde_json::json!({
            "typ": "player",
            "client_id": client_id,
            "display_index": display_index,
            "exp": now + PLAYER_CAPABILITY_TTL_SECS,
            "iat": now,
        })
        .to_string();
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC accepts any key length");
        mac.update(payload.as_bytes());
        let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        let body = URL_SAFE_NO_PAD.encode(payload.as_bytes());
        format!("{}.{}", body, sig)
    }

    pub fn player_capability_display_index(&self, token: &str, client_id: &str) -> Option<i64> {
        let payload = self.decode_signed_payload(token)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs();
        if payload.get("typ").and_then(|v| v.as_str()) != Some("player")
            || payload.get("client_id").and_then(|v| v.as_str()) != Some(client_id)
            || !payload.get("exp").and_then(|v| v.as_u64()).is_some_and(|exp| exp > now)
        {
            return None;
        }
        payload.get("display_index").and_then(|v| v.as_i64())
    }

    pub fn verify_player_capability(
        &self,
        token: &str,
        client_id: &str,
        display_index: Option<i64>,
    ) -> bool {
        self.player_capability_display_index(token, client_id)
            .is_some_and(|capability_index| display_index.is_none_or(|index| capability_index == index))
    }

    fn decode_signed_payload(&self, token: &str) -> Option<serde_json::Value> {
        if token.len() > MAX_SIGNED_TOKEN_BYTES {
            return None;
        }
        let (body, sig) = token.rsplit_once('.')?;
        if body.len() > MAX_SIGNED_PAYLOAD_BYTES * 2 || sig.len() > 256 {
            return None;
        }
        let payload_bytes: Vec<u8> = URL_SAFE_NO_PAD.decode(body.as_bytes()).ok()?;
        if payload_bytes.len() > MAX_SIGNED_PAYLOAD_BYTES {
            return None;
        }
        let sig_bytes: Vec<u8> = URL_SAFE_NO_PAD.decode(sig.as_bytes()).ok()?;
        let valid = std::iter::once(&self.key)
            .chain(self.accepted_keys.iter())
            .any(|key| {
                let Ok(mut mac) = HmacSha256::new_from_slice(key) else {
                    return false;
                };
                mac.update(&payload_bytes);
                mac.finalize().into_bytes().ct_eq(&sig_bytes).unwrap_u8() == 1
            });
        if !valid {
            return None;
        }
        serde_json::from_slice(&payload_bytes).ok()
    }

    pub fn issue_step_up_for(&self, username: &str, scope: &str) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs();
        let exp = now + Self::step_up_ttl(scope);
        let payload = serde_json::json!({ "sub": username, "scope": scope, "exp": exp }).to_string();
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC accepts any key length");
        mac.update(payload.as_bytes());
        let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        let body = URL_SAFE_NO_PAD.encode(payload.as_bytes());
        format!("{}.{}", body, sig)
    }

    pub fn verify_step_up(&self, token: &str, username: &str, scope: &str) -> bool {
        let Some(payload) = self.decode_signed_payload(token) else {
            return false;
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs();
        payload.get("exp").and_then(|v| v.as_u64()).is_some_and(|exp| exp > now)
            && payload.get("sub").and_then(|v| v.as_str()) == Some(username)
            && payload.get("scope").and_then(|v| v.as_str()) == Some(scope)
    }

    pub fn step_up_cookie_value(&self, username: &str, scope: &str, secure: bool) -> Option<String> {
        self.step_up_cookie_value_for_token(&self.issue_step_up_for(username, scope), scope, secure)
    }

    pub fn step_up_cookie_value_for_token(&self, token: &str, scope: &str, secure: bool) -> Option<String> {
        if !secure {
            return None;
        }
        let ttl = Self::step_up_ttl(scope);
        Some(format!(
            "screentra_cast_step_up={}; Path=/; Max-Age={}; HttpOnly; SameSite=Strict{}",
            token, ttl, "; Secure"
        ))
    }

    pub fn clear_step_up_cookie_value(secure: bool) -> Option<String> {
        secure.then(|| "screentra_cast_step_up=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict; Secure".to_string())
    }

    pub fn step_up_ttl(_scope: &str) -> u64 {
        300
    }

    pub fn supported_step_up_scope(scope: &str) -> bool {
        matches!(scope, "server-update" | "addon-execution-approval")
    }

    pub async fn token_payload(&self, token: &str) -> Option<serde_json::Value> {
        if !self.verify_persistent(token).await {
            return None;
        }
        self.decode_signed_payload(token)
    }

    pub fn verify(&self, token: &str) -> bool {
        let Some(v) = self.decode_signed_payload(token) else {
            return false;
        };
        let Some(exp) = v.get("exp").and_then(|x| x.as_u64()) else {
            return false;
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs();
        if exp <= now {
            return false;
        }
        if self
            .revoked
            .read()
            .map(|s| s.contains(token))
            .unwrap_or(false)
        {
            return false;
        }
        true
    }

    pub async fn verify_persistent(&self, token: &str) -> bool {
        if !self.verify(token) {
            return false;
        }
        let Some(repository) = self.repository() else {
            return true;
        };
        let Some(payload) = self.decode_signed_payload(token) else {
            return false;
        };
        let token_user = payload.get("sub").and_then(|v| v.as_str()).unwrap_or("");
        let token_role = payload.get("role").and_then(|v| v.as_str()).unwrap_or("");
        let Ok(Some((session_user, user_role, active))) = repository.session_principal(token).await else {
            return false;
        };
        if !session_user.eq_ignore_ascii_case(token_user) {
            return false;
        }
        match (user_role, active) {
            (Some(role), Some(true)) => role == token_role,
            // Preserve the legacy environment-admin session only while there
            // is no active database administrator. Once a real admin exists,
            // the environment fallback cannot remain a backdoor.
            (None, None) => {
                token_user.eq_ignore_ascii_case("admin")
                    && token_role == "admin"
                    && repository.count_active_admins().await.ok() == Some(0)
            }
            _ => false,
        }
    }

    pub fn revoke(&self, token: &str) {
        if token.len() > MAX_SIGNED_TOKEN_BYTES {
            return;
        }
        // In-memory
        if let Ok(mut set) = self.revoked.write() {
            set.insert(token.to_string());
        }
    }

    pub async fn revoke_persistent(&self, token: &str) {
        self.revoke(token);
        if let Some(repository) = self.repository() {
            if let Err(error) = repository.revoke_session(token).await {
                log::warn!("auth: failed to persist token revocation: {error}");
            }
        }
    }

    pub fn gc_revocations(&self) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs();
        let mut drop = Vec::new();
        if let Ok(set) = self.revoked.read() {
            for tok in set.iter() {
                if let Some((body, _)) = tok.rsplit_once('.') {
                    if body.len() > MAX_SIGNED_PAYLOAD_BYTES * 2 {
                        continue;
                    }
                    let payload_bytes: Vec<u8> = match URL_SAFE_NO_PAD.decode(body.as_bytes()) {
                        Ok(b) => b,
                        Err(_) => continue,
                    };
                    if payload_bytes.len() > MAX_SIGNED_PAYLOAD_BYTES {
                        continue;
                    }
                    let payload_str = match std::str::from_utf8(&payload_bytes) {
                        Ok(s) => s,
                        Err(_) => continue,
                    };
                    let v: serde_json::Value = match serde_json::from_str(payload_str) {
                        Ok(v) => v,
                        Err(_) => continue,
                    };
                    if let Some(exp) = v.get("exp").and_then(|x| x.as_u64()) {
                        if exp <= now {
                            drop.push(tok.clone());
                        }
                    }
                }
            }
        }
        if let Ok(mut set) = self.revoked.write() {
            for d in drop {
                set.remove(&d);
            }
        }
    }
}

#[derive(Debug, Clone)]
struct DbLoginUser {
    username: String,
    role: String,
}

pub fn hash_password(password: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .expect("Argon2 password hashing failed")
        .to_string()
}

/// `verify_password` on the blocking pool: Argon2 takes tens of milliseconds of CPU, which would otherwise stall an
/// async worker thread (and every request queued on it) for each login, step-up or PIN check.
pub async fn verify_password_off_thread(password: &str, stored: &str) -> bool {
    let (password, stored) = (password.to_owned(), stored.to_owned());
    tokio::task::spawn_blocking(move || verify_password(&password, &stored))
        .await
        .unwrap_or(false)
}

pub fn verify_password(password: &str, stored: &str) -> bool {
    if let Ok(parsed) = PasswordHash::new(stored) {
        return Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok();
    }

    // Legacy records used sha256:<salt>:<hex digest>. Keep accepting this
    // format so existing accounts can migrate without a forced reset.
    let Some(rest) = stored.strip_prefix("sha256:") else {
        return false;
    };
    let Some((salt, expected)) = rest.split_once(':') else {
        return false;
    };
    let mut h = Sha256::new();
    h.update(salt.as_bytes());
    h.update(b":");
    h.update(password.as_bytes());
    let got = format!("{:x}", h.finalize());
    got.as_bytes().ct_eq(expected.as_bytes()).unwrap_u8() == 1
}

fn password_hash_needs_upgrade(stored: &str) -> bool {
    !stored.starts_with("$argon2id$")
}

async fn authenticate_db_user(
    repository: &AuthRepository,
    username: &str,
    password: &str,
) -> Option<DbLoginUser> {
    let user = username.trim();
    if user.is_empty() {
        return None;
    }
    let row = repository
        .find_active_user_credentials(user)
        .await
        .ok()
        .flatten()?;
    if !verify_password_off_thread(password, &row.2).await {
        return None;
    }
    let now = chrono::Utc::now().to_rfc3339();
    if password_hash_needs_upgrade(&row.2) {
        let upgraded = hash_password(password);
        if let Err(error) = repository
            .update_user_password(&row.0, &upgraded, &now)
            .await
        {
            log::warn!("auth: legacy password hash upgrade failed for {}: {}", row.0, error);
        }
    }
    let _ = repository.record_user_login(&row.0, &now).await;
    Some(DbLoginUser {
        username: row.0,
        role: row.1,
    })
}

fn verify_env_admin_password(password: &str) -> bool {
    let expected = std::env::var("SIGNAGE_ADMIN_PASSWORD_HASH")
        .ok()
        .unwrap_or_else(|| {
            let raw =
                std::env::var("SIGNAGE_ADMIN_PASSWORD").unwrap_or_else(|_| "admin".to_string());
            let mut h = Sha256::new();
            h.update(raw.as_bytes());
            format!("{:x}", h.finalize())
        });
    let mut provided = Sha256::new();
    provided.update(password.as_bytes());
    let provided_hex = format!("{:x}", provided.finalize());
    provided_hex
        .as_bytes()
        .ct_eq(expected.as_bytes())
        .unwrap_u8()
        == 1
}

async fn current_token_payload(
    auth: &AuthState,
    headers: &HeaderMap,
) -> Option<serde_json::Value> {
    let token = extract_token(headers)?;
    auth.token_payload(&token).await
}

async fn current_username(auth: &AuthState, headers: &HeaderMap) -> Option<String> {
    current_token_payload(auth, headers)
        .await
        .as_ref()
        .and_then(|p| p.get("sub"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .map(|v| v.to_string())
}

fn google_configured() -> bool {
    crate::oidc::missing_config().is_none()
}

pub(crate) const GOOGLE_ADMIN_CALLBACK: &str = "/api/auth/google/callback";

pub(crate) fn request_is_https(headers: &HeaderMap) -> bool {
    if let Some(proto) = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(',').next().unwrap_or(v).trim().to_ascii_lowercase())
    {
        if proto == "https" {
            return true;
        }
    }
    for name in [header::ORIGIN, header::REFERER] {
        if let Some(v) = headers.get(name).and_then(|v| v.to_str().ok()) {
            if v.starts_with("https://") {
                return true;
            }
            if v.starts_with("http://") {
                return false;
            }
        }
    }
    std::env::var("SIGNAGE_PUBLIC_URL")
        .map(|v| v.trim_start().starts_with("https://"))
        .unwrap_or(false)
}

fn session_cookie_value(headers: &HeaderMap, token: &str, ttl: u64) -> Option<String> {
    if !request_is_https(headers) {
        // On plain HTTP installs the admin UI uses the JSON token stored in
        // localStorage. Do not emit an insecure signage_session cookie: Firefox
        // rejects it when an older Secure cookie with the same name exists,
        // causing the visible "existing secure cookie" login warning.
        return None;
    }
    Some(format!(
        "signage_session={}; Path=/; HttpOnly; SameSite=Lax; Secure; Max-Age={}",
        token, ttl
    ))
}

fn clear_session_cookie_value(headers: &HeaderMap) -> Option<&'static str> {
    if request_is_https(headers) {
        Some("signage_session=; Path=/; HttpOnly; SameSite=Lax; Secure; Max-Age=0")
    } else {
        None
    }
}

fn google_start(headers: &HeaderMap, mode: &str, username: Option<&str>) -> Result<Response, (StatusCode, String)> {
    let cfg = crate::oidc::Config::from_env().map_err(|m| (StatusCode::SERVICE_UNAVAILABLE, m))?;
    let started = crate::oidc::begin(&cfg, &format!("admin-{mode}"), serde_json::json!({"username": username.unwrap_or("")}), GOOGLE_ADMIN_CALLBACK, None);
    let mut resp = Json(serde_json::json!({"configured": true, "url": started.url})).into_response();
    let secure = request_is_https(headers) || cfg.public_base.starts_with("https://");
    if let Ok(v) = HeaderValue::from_str(&crate::oidc::binding_cookie(&started.binding, secure)) {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    Ok(resp)
}

#[derive(Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

#[derive(Deserialize)]
pub struct GoogleCallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

#[derive(Serialize)]
pub struct LoginResponse {
    pub token: String,
    pub expires_in: u64,
    pub username: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_up_token: Option<String>,
}

/// CSRF guard for POST /api/auth/login.
///
/// Compares the `Origin` header (preferred) or `Referer` header against the
/// `Host` header. Tolerates absent Origin (curl, server-side scripts) — but
/// rejects mismatched origins, which is what a browser cross-origin POST
/// would send.
///
/// Returns Ok(()) on allow, Err on reject.
pub fn csrf_check_login(headers: &HeaderMap) -> Result<(), (StatusCode, String)> {
    let host = match headers.get(header::HOST) {
        Some(h) => h.to_str().unwrap_or("").to_string(),
        None => return Ok(()), // No Host header is unusual; allow.
    };
    let host_trim = host.split(':').next().unwrap_or("");

    if let Some(o) = headers.get(header::ORIGIN) {
        if let Ok(o) = o.to_str() {
            // Origin format: scheme://host[:port]
            let o = o.trim_end_matches('/');
            let origin_host = o
                .split_once("://")
                .map(|(_, h)| h)
                .unwrap_or("")
                .split(':')
                .next()
                .unwrap_or("");
            if origin_host != host_trim && !origin_host.is_empty() {
                log::warn!("csrf: login attempt from origin={} (host={})", o, host);
                return Err((
                    StatusCode::FORBIDDEN,
                    "Cross-origin login rejected".to_string(),
                ));
            }
        }
    } else if let Some(r) = headers.get(header::REFERER) {
        if let Ok(r) = r.to_str() {
            let r = r.trim_end_matches('/');
            let referer_host = r
                .split_once("://")
                .map(|(_, h)| h)
                .unwrap_or("")
                .split('/')
                .next()
                .unwrap_or("")
                .split(':')
                .next()
                .unwrap_or("");
            if referer_host != host_trim && !referer_host.is_empty() {
                log::warn!("csrf: login attempt from referer={} (host={})", r, host);
                return Err((
                    StatusCode::FORBIDDEN,
                    "Cross-origin login rejected".to_string(),
                ));
            }
        }
    }
    // No Origin or Referer: will accept (e.g. curl from operator).
    Ok(())
}

/// CSRF guard for state-changing requests authenticated by the session cookie.
/// Bearer-token API clients do not use this path; browsers using the HttpOnly
/// cookie must prove that Origin or Referer belongs to the request Host.
pub fn csrf_check_state_change(headers: &HeaderMap) -> Result<(), (StatusCode, String)> {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .ok_or((StatusCode::FORBIDDEN, "CSRF origin required".to_string()))?;
    let source = headers
        .get(header::ORIGIN)
        .or_else(|| headers.get(header::REFERER))
        .and_then(|value| value.to_str().ok())
        .ok_or((StatusCode::FORBIDDEN, "CSRF origin required".to_string()))?;
    let source_url = Url::parse(source).map_err(|_| {
        (StatusCode::FORBIDDEN, "Invalid CSRF origin".to_string())
    })?;
    let source_host = source_url.host_str().unwrap_or("").to_ascii_lowercase();
    let expected_url = Url::parse(&format!("{}://{}", source_url.scheme(), host)).map_err(|_| {
        (StatusCode::FORBIDDEN, "Invalid request host".to_string())
    })?;
    let expected_host = expected_url.host_str().unwrap_or("").to_ascii_lowercase();
    let ports_match = expected_url.port_or_known_default() == source_url.port_or_known_default();
    if source_host.is_empty() || source_host != expected_host || !ports_match {
        log::warn!("csrf: state-changing request from origin={} (host={})", source, host);
        return Err((
            StatusCode::FORBIDDEN,
            "Cross-origin state change rejected".to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod csrf_tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderName, HeaderValue};

    fn map_with(items: &[(&str, &str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in items {
            m.insert(
                HeaderName::from_bytes(k.as_bytes()).expect("test header name"),
                HeaderValue::from_str(v).expect("test header value"),
            );
        }
        m
    }

    #[test]
    fn state_change_requires_same_origin() {
        let same = map_with(&[
            ("host", "screentra-cast.home.arpa:3000"),
            ("origin", "http://screentra-cast.home.arpa:3000"),
        ]);
        assert!(csrf_check_state_change(&same).is_ok());
        let cross = map_with(&[
            ("host", "screentra-cast.home.arpa:3000"),
            ("origin", "http://evil.example"),
        ]);
        assert!(csrf_check_state_change(&cross).is_err());
        assert!(csrf_check_state_change(&map_with(&[("host", "screentra-cast.home.arpa:3000")])).is_err());
    }

    #[test]
    fn csrf_allows_same_origin() {
        let m = map_with(&[
            ("host", "screentra-cast.home.arpa:3000"),
            ("origin", "http://screentra-cast.home.arpa:3000"),
        ]);
        assert!(csrf_check_login(&m).is_ok());
    }

    #[test]
    fn csrf_rejects_cross_origin() {
        let m = map_with(&[
            ("host", "screentra-cast.home.arpa:3000"),
            ("origin", "http://evil.example.com"),
        ]);
        assert!(matches!(
            csrf_check_login(&m),
            Err((StatusCode::FORBIDDEN, _))
        ));
    }

    #[test]
    fn csrf_rejects_cross_referer() {
        let m = map_with(&[
            ("host", "screentra-cast.home.arpa:3000"),
            ("referer", "http://evil.example.com/login"),
        ]);
        assert!(matches!(
            csrf_check_login(&m),
            Err((StatusCode::FORBIDDEN, _))
        ));
    }

    #[test]
    fn csrf_allows_no_origin_or_referer() {
        let m = map_with(&[("host", "screentra-cast.home.arpa:3000")]);
        assert!(csrf_check_login(&m).is_ok());
    }

    #[test]
    fn csrf_allows_https_matching_host() {
        let m = map_with(&[
            ("host", "screentra-cast.home.arpa:3000"),
            ("origin", "https://screentra-cast.home.arpa:3000"),
        ]);
        assert!(csrf_check_login(&m).is_ok());
    }
}

pub async fn login(
    State(state): State<AuthAppState>,
    headers: HeaderMap,
    conn: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    Json(body): Json<LoginRequest>,
) -> Result<Response, (StatusCode, String)> {
    // Rate-limit by client IP. We deliberately use the socket peer identity
    // (X-Forwarded-For honoured only when behind a trusted proxy). 5 attempts
    // per 5 minutes by default prevents brute-force password guessing.
    // CSRF check: reject cross-origin POSTs to /api/auth/login.
    csrf_check_login(&headers)?;

    let ip = client_ip(&headers, conn.as_ref().map(|info| info.0 .0.ip()));
    let auth = &state.auth;
    // Failed attempts are limited per account and source address, so one
    // device guessing passwords cannot lock every administrator out; a looser
    // per-address bucket stops one source from spraying many accounts.
    let account_key = login_limit_key(&ip, body.username.as_deref());
    let decision = match auth.login_limiter().check(&format!("login-ip:{ip}"), POLICY_AUTH_LOGIN_IP) {
        Decision::Allow => auth.login_limiter().check(&account_key, POLICY_AUTH_LOGIN),
        deny => deny,
    };
    match decision {
        Decision::Allow => {}
        Decision::Deny { retry_after_secs } => {
            log::warn!(
                "rate-limit: login attempt from ip={} blocked; retry_in={}s",
                ip,
                retry_after_secs
            );
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                format!("Too many login attempts; retry in {}s", retry_after_secs),
            ));
        }
    }

    let username_input = body.username.as_deref().unwrap_or("").trim();
    let db_has_active_admin = state
        .repository
        .count_active_admins()
        .await
        .ok()
        .map(|count| count > 0);
    let login_user = if !username_input.is_empty() {
        authenticate_db_user(&state.repository, username_input, &body.password).await
    } else {
        None
    };
    let (username, role) = if let Some(user) = login_user {
        (user.username, user.role)
    } else if db_has_active_admin == Some(false)
        && (username_input.is_empty() || username_input.eq_ignore_ascii_case("admin"))
        && verify_env_admin_password(&body.password)
    {
        ("admin".to_string(), "admin".to_string())
    } else {
        log::warn!(
            "auth: failed login from ip={} user={} (invalid credentials)",
            ip,
            username_input
        );
        return Err((StatusCode::UNAUTHORIZED, "Invalid credentials".to_string()));
    };
    // Evict the successful attempt from the rate limiter so it does not
    // count against the 5-attempt failed-login budget.
    auth.login_limiter().evict(&account_key);

    log::info!(
        "auth: successful login from ip={} user={} role={}",
        ip,
        username,
        role
    );
    let token = auth.issue_for(&username, &role);
    let ttl = auth.ttl_seconds();
    // Persist session to DB so it survives server restarts
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs() as i64;
    let expires_at_secs = now + ttl as i64;
    if let Err(e) = state
        .repository
        .create_session(&token, &username, expires_at_secs)
        .await
    {
        log::warn!("auth: failed to persist session for {}: {}", username, e);
    }
    if let Some(scope) = body.step_up_scope.as_deref() {
        if !AuthState::supported_step_up_scope(scope) {
            return Err((StatusCode::BAD_REQUEST, "unsupported step-up scope".to_string()));
        }
    }
    let step_up_token = body
        .step_up_scope
        .as_deref()
        .map(|scope| auth.issue_step_up_for(&username, scope));
    let mut resp = Json(LoginResponse {
        token: token.clone(),
        expires_in: ttl,
        username: username.clone(),
        role,
        step_up_token,
    })
        .into_response();
    if let Some(cookie) = session_cookie_value(&headers, &token, ttl) {
        if let Ok(val) = HeaderValue::from_str(&cookie) {
            resp.headers_mut().insert(header::SET_COOKIE, val);
        }
    }
    if let Some(scope) = body.step_up_scope.as_deref() {
        if let Some(cookie) = auth.step_up_cookie_value(
            &username,
            scope,
            request_is_https(&headers),
        ) {
            if let Ok(val) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().append(header::SET_COOKIE, val);
            }
        }
    }
    Ok(resp)
}

async fn record_step_up_audit(
    repository: &AuthRepository,
    principal: &crate::middleware::AuthenticatedPrincipal,
    outcome: &str,
    detail: &str,
) {
    let now = Utc::now().to_rfc3339();
    let _ = repository
        .record_audit_event(
            &principal.username,
            &principal.role,
            "step_up_authentication",
            "step-up",
            outcome,
            detail,
            &now,
        )
        .await;
}

#[derive(Deserialize)]
pub struct StepUpRequest {
    pub password: String,
    pub scope: String,
}

pub async fn step_up(
    State(state): State<AuthAppState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    headers: HeaderMap,
    Json(body): Json<StepUpRequest>,
) -> Result<Response, (StatusCode, String)> {
    if !AuthState::supported_step_up_scope(&body.scope) {
        record_step_up_audit(
            &state.repository,
            &principal,
            "failure",
            "unsupported step-up scope",
        )
        .await;
        return Err((StatusCode::BAD_REQUEST, "unsupported step-up scope".to_string()));
    }
    let limiter_key = format!("step-up:{}:{}", principal.username, body.scope);
    match state
        .auth
        .login_limiter()
        .check(&limiter_key, POLICY_AUTH_LOGIN)
    {
        Decision::Allow => {}
        Decision::Deny { retry_after_secs } => {
            record_step_up_audit(
                &state.repository,
                &principal,
                "failure",
                "step-up rate limit exceeded",
            )
            .await;
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                format!("Too many step-up attempts; retry in {}s", retry_after_secs),
            ));
        }
    }
    let stored_hash = match state
        .repository
        .get_active_password_hash(&principal.username)
        .await
    {
        Ok(hash) => hash,
        Err(_) => {
            record_step_up_audit(
                &state.repository,
                &principal,
                "failure",
                "step-up password lookup failed",
            )
            .await;
            return Err((StatusCode::INTERNAL_SERVER_ERROR, "step-up unavailable".to_string()));
        }
    };
    let valid = if let Some(hash) = stored_hash.as_deref() {
        verify_password_off_thread(&body.password, hash).await
    } else {
        let legacy_admin = if principal.username.eq_ignore_ascii_case("admin") {
            state
                .repository
                .count_active_admins()
                .await
                .ok()
                .map(|count| count == 0)
                .unwrap_or(false)
        } else {
            false
        };
        legacy_admin && verify_env_admin_password(&body.password)
    };
    if !valid {
        record_step_up_audit(
            &state.repository,
            &principal,
            "failure",
            "step-up password verification failed",
        )
        .await;
        return Err((StatusCode::UNAUTHORIZED, "step-up failed".to_string()));
    }
    state.auth.login_limiter().evict(&limiter_key);
    record_step_up_audit(
        &state.repository,
        &principal,
        "success",
        "step-up authentication granted",
    )
    .await;
    let step_up_token = state.auth.issue_step_up_for(&principal.username, &body.scope);
    let mut response = Json(serde_json::json!({
        "success": true,
        "scope": body.scope,
        "expires_in": AuthState::step_up_ttl(&body.scope),
        "step_up_token": step_up_token.clone(),
    }))
        .into_response();
    let cookie = state.auth.step_up_cookie_value_for_token(
        &step_up_token,
        &body.scope,
        request_is_https(&headers),
    );
    if let Some(cookie) = cookie {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            response.headers_mut().insert(header::SET_COOKIE, value);
        }
    }
    Ok(response)
}

pub async fn clear_step_up(State(_state): State<AuthAppState>, headers: HeaderMap) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    if let Some(cookie) = AuthState::clear_step_up_cookie_value(request_is_https(&headers)) {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            response.headers_mut().insert(header::SET_COOKIE, value);
        }
    }
    response
}

pub async fn logout(State(state): State<AuthAppState>, headers: HeaderMap) -> Response {
    if let Some(tok) = extract_token(&headers) {
        state.auth.revoke_persistent(&tok).await;
        log::info!("auth: logout (token revoked)");
    } else {
        log::info!("auth: logout (no token)");
    }
    let mut resp = (StatusCode::NO_CONTENT, "").into_response();
    if let Some(cookie) = clear_session_cookie_value(&headers) {
        if let Ok(val) = HeaderValue::from_str(cookie) {
            resp.headers_mut().insert(header::SET_COOKIE, val);
        }
    }
    resp
}

pub async fn status(
    State(state): State<AuthAppState>,
    headers: HeaderMap,
) -> Json<serde_json::Value> {
    let token = extract_token(&headers);
    let payload = match token.as_deref() {
        Some(token) => state.auth.token_payload(token).await,
        None => None,
    };
    let authenticated = payload.is_some();
    Json(serde_json::json!({
        "authenticated": authenticated,
        "ttl_seconds": state.auth.ttl_seconds(),
        "username": payload.as_ref().and_then(|p| p.get("sub")).and_then(|v| v.as_str()).unwrap_or(""),
        "role": payload.as_ref().and_then(|p| p.get("role")).and_then(|v| v.as_str()).unwrap_or(""),
    }))
}

#[derive(Deserialize)]
pub struct LoginRequest {
    #[serde(default)]
    pub username: Option<String>,
    pub password: String,
    #[serde(default)]
    pub step_up_scope: Option<String>,
}

pub async fn account_status(
    State(state): State<AuthAppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let username = current_username(&state.auth, &headers)
        .await
        .ok_or((StatusCode::UNAUTHORIZED, "auth required".to_string()))?;
    if username == "admin" {
        return Ok(Json(
            serde_json::json!({"username":"admin","role":"admin","env_admin":true,"google_configured":google_configured(),"google_bound":false,"google_email":null}),
        ));
    }
    let user = state
        .repository
        .get_user_account(&username)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "User not found".to_string()))?;
    Ok(Json(serde_json::json!({
        "username": user.0,
        "display_name": user.1,
        "role": user.2,
        "active": user.3,
        "google_email": user.4.clone(),
        "google_bound": user.4.is_some(),
        "env_admin": false,
        "google_configured": google_configured(),
    })))
}

pub async fn change_password(
    State(state): State<AuthAppState>,
    headers: HeaderMap,
    Json(body): Json<ChangePasswordRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let username = current_username(&state.auth, &headers)
        .await
        .ok_or((StatusCode::UNAUTHORIZED, "auth required".to_string()))?;
    if username == "admin" {
        return Err((
            StatusCode::BAD_REQUEST,
            "Built-in admin password is managed by SIGNAGE_ADMIN_PASSWORD".to_string(),
        ));
    }
    if body.new_password.len() < 8 {
        return Err((
            StatusCode::BAD_REQUEST,
            "New password must be at least 8 characters".to_string(),
        ));
    }
    let stored = state
        .repository
        .get_active_password_hash(&username)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "User not found".to_string()))?;
    if !verify_password_off_thread(&body.current_password, &stored).await {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Current password is incorrect".to_string(),
        ));
    }
    let now = chrono::Utc::now().to_rfc3339();
    let hash = hash_password(&body.new_password);
    state
        .repository
        .update_user_password(&username, &hash, &now)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".to_string()))?;
    Ok(Json(serde_json::json!({"ok":true})))
}

pub async fn google_bind_url(
    State(state): State<AuthAppState>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    let username = current_username(&state.auth, &headers)
        .await
        .ok_or((StatusCode::UNAUTHORIZED, "auth required".to_string()))?;
    if username == "admin" {
        return Err((
            StatusCode::BAD_REQUEST,
            "Create a database admin user before binding Google SSO".to_string(),
        ));
    }
    google_start(&headers, "bind", Some(&username))
}

pub async fn google_login_url(
    headers: HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    google_start(&headers, "login", None)
}

pub async fn google_unbind(
    State(state): State<AuthAppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let username = current_username(&state.auth, &headers)
        .await
        .ok_or((StatusCode::UNAUTHORIZED, "auth required".to_string()))?;
    if username == "admin" {
        return Err((
            StatusCode::BAD_REQUEST,
            "Built-in admin has no Google binding".to_string(),
        ));
    }
    state
        .repository
        .clear_google_binding(&username, &chrono::Utc::now().to_rfc3339())
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".to_string()))?;
    Ok(Json(serde_json::json!({"ok":true})))
}

pub async fn google_callback(
    State(state): State<AuthAppState>,
    headers: HeaderMap,
    Query(q): Query<GoogleCallbackQuery>,
) -> Response {
    let secure = request_is_https(&headers);
    let fail = |msg: &str| {
        let mut r = Redirect::temporary(&format!(
            "/?google_error={}",
            url::form_urlencoded::byte_serialize(msg.as_bytes()).collect::<String>()
        ))
        .into_response();
        if let Ok(v) = HeaderValue::from_str(&crate::oidc::clear_binding_cookie(secure)) {
            r.headers_mut().append(header::SET_COOKIE, v);
        }
        r
    };
    if let Some(e) = q.error.as_deref() {
        return fail(e);
    }
    let Some(code) = q.code.as_deref() else {
        return fail("missing_code");
    };
    let pending = match crate::oidc::take_pending(&headers, q.state.as_deref().unwrap_or("")) {
        Ok(p) if p.purpose.starts_with("admin-") => p,
        Ok(_) => return fail("bad_state"),
        Err(e) => return fail(&e),
    };
    let st = pending.data.clone();
    let mode = pending.purpose.trim_start_matches("admin-").to_string();
    let mode = mode.as_str();
    if mode == "bind" {
        // The pending sign-in was created by an authenticated request and is bound to this
        // browser by cookie.  If this browser is signed in as someone else, refuse.
        let expected = st.get("username").and_then(|v| v.as_str()).unwrap_or("");
        if expected.is_empty() {
            return fail("bind_session_mismatch");
        }
        if let Some(current) = current_username(&state.auth, &headers).await {
            if current != expected {
                return fail("bind_session_mismatch");
            }
        }
    }
    let cfg = match crate::oidc::Config::from_env() {
        Ok(c) => c,
        Err(_) => return fail("google_not_configured"),
    };
    let info = match crate::oidc::finish(&cfg, &pending, code).await {
        Ok(i) => i,
        Err(e) => {
            log::warn!("google sign-in rejected: {}", e);
            return fail(&e);
        }
    };
    if mode == "bind" {
        let username = st.get("username").and_then(|v| v.as_str()).unwrap_or("");
        if username.is_empty() || username == "admin" {
            return fail("bad_bind_user");
        }
        // Only a Google-verified email is recorded.
        let email = info.email.clone().unwrap_or_default();
        if let Err(e) = state
            .repository
            .bind_google_account(
                username,
                &info.sub,
                &email,
                &chrono::Utc::now().to_rfc3339(),
            )
            .await
        {
            log::warn!("google bind failed: {}", e);
            return fail("bind_failed");
        }
        return Redirect::temporary("/?google_bind=ok").into_response();
    }
    if mode == "login" {
        let (username, role) = match state.repository.find_active_google_user(&info.sub).await {
            Ok(Some(v)) => v,
            Ok(None) | Err(_) => return fail("google_account_not_bound"),
        };
        let token = state.auth.issue_for(&username, &role);
        let ttl = state.auth.ttl_seconds();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs() as i64;
        if state
            .repository
            .create_session(&token, &username, now + ttl as i64)
            .await
            .is_err()
        {
            return fail("session_persist_failed");
        }
        let mut resp = Redirect::temporary("/?google_login=ok").into_response();
        if let Some(cookie) = session_cookie_value(&headers, &token, ttl) {
            if let Ok(val) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().insert(header::SET_COOKIE, val);
            }
        }
        return resp;
    }
    fail("bad_mode")
}

pub fn extract_token(headers: &HeaderMap) -> Option<String> {
    if let Some(auth) = headers.get(header::AUTHORIZATION) {
        if let Ok(s) = auth.to_str() {
            if let Some(rest) = s.strip_prefix("Bearer ") {
                return Some(rest.trim().to_string());
            }
        }
    }
    if let Some(cookie) = headers.get(header::COOKIE) {
        if let Ok(s) = cookie.to_str() {
            for part in s.split(';') {
                let part = part.trim();
                if let Some(rest) = part.strip_prefix("signage_session=") {
                    return Some(rest.to_string());
                }
            }
        }
    }
    None
}

pub fn extract_step_up_token(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers.get("x-screentra-step-up") {
        if let Ok(token) = value.to_str() {
            if !token.trim().is_empty() {
                return Some(token.trim().to_string());
            }
        }
    }
    headers.get(header::COOKIE).and_then(|cookie| {
        cookie.to_str().ok()?.split(';').find_map(|part| {
            part.trim()
                .strip_prefix("screentra_cast_step_up=")
                .map(str::to_string)
        })
    })
}

#[derive(Copy, Clone)]
#[allow(dead_code)]
pub struct AuthUser;

/// Rate-limit key for failed logins: one bucket per source address and account.
pub fn login_limit_key(ip: &str, username: Option<&str>) -> String {
    let account = username.unwrap_or("").trim().to_lowercase();
    let account = if account.is_empty() { "admin".to_string() } else { account };
    format!("login:{ip}:{account}")
}

/// One trusted reverse-proxy address or network (`10.0.0.0/8`, `::1`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustedNet {
    addr: std::net::IpAddr,
    prefix: u8,
}

impl TrustedNet {
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        let (addr, prefix) = match value.split_once('/') {
            Some((addr, prefix)) => (addr.trim(), Some(prefix.trim().parse::<u8>().ok()?)),
            None => (value, None),
        };
        let addr: std::net::IpAddr = addr.parse().ok()?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.unwrap_or(max);
        (prefix <= max).then_some(Self { addr, prefix })
    }

    pub fn contains(&self, ip: std::net::IpAddr) -> bool {
        use std::net::IpAddr;
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
            other => other,
        };
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = if self.prefix == 0 { 0 } else { u32::MAX << (32 - u32::from(self.prefix)) };
                (u32::from(net) & mask) == (u32::from(ip) & mask)
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = if self.prefix == 0 { 0 } else { u128::MAX << (128 - u32::from(self.prefix)) };
                (u128::from(net) & mask) == (u128::from(ip) & mask)
            }
            _ => false,
        }
    }
}

/// Trusted reverse proxies from the environment.
///
/// - `SIGNAGE_TRUSTED_PROXIES`: comma-separated IPs or CIDR networks whose
///   `X-Forwarded-For` / `X-Real-IP` headers are believed.
/// - `SIGNAGE_TRUSTED_PROXY=1` (legacy switch): trusts a proxy on the same host
///   (127.0.0.1 and ::1) only. It no longer makes the headers trusted from anyone.
pub fn trusted_proxies_from_env() -> Vec<TrustedNet> {
    let mut nets: Vec<TrustedNet> = std::env::var("SIGNAGE_TRUSTED_PROXIES")
        .ok()
        .map(|value| value.split(',').filter_map(TrustedNet::parse).collect())
        .unwrap_or_default();
    if matches!(
        std::env::var("SIGNAGE_TRUSTED_PROXY").ok().as_deref(),
        Some("1") | Some("true") | Some("yes")
    ) {
        nets.extend(["127.0.0.0/8", "::1"].iter().filter_map(|net| TrustedNet::parse(net)));
    }
    nets
}

/// The address a request really came from, for rate limits and audit logs.
///
/// The TCP peer address is used unless the peer is a configured trusted proxy;
/// only then are `X-Forwarded-For` (right-most address that is not itself a
/// trusted proxy) and `X-Real-IP` consulted. `peer` is `None` only when the
/// server runs without connect info (unit tests), giving "unknown".
pub fn resolve_client_ip(
    headers: &HeaderMap,
    peer: Option<std::net::IpAddr>,
    trusted: &[TrustedNet],
) -> String {
    let Some(peer) = peer else {
        return "unknown".to_string();
    };
    let is_trusted = |ip: std::net::IpAddr| trusted.iter().any(|net| net.contains(ip));
    if !is_trusted(peer) {
        return peer.to_string();
    }
    if let Some(forwarded) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        let hops: Vec<std::net::IpAddr> = forwarded
            .split(',')
            .filter_map(|hop| hop.trim().parse::<std::net::IpAddr>().ok())
            .collect();
        if let Some(client) = hops.iter().rev().find(|ip| !is_trusted(**ip)) {
            return client.to_string();
        }
        if let Some(first) = hops.first() {
            return first.to_string();
        }
    }
    if let Some(real) = headers
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<std::net::IpAddr>().ok())
    {
        return real.to_string();
    }
    peer.to_string()
}

/// [`resolve_client_ip`] with the trusted proxies from the environment.
pub fn client_ip(headers: &HeaderMap, peer: Option<std::net::IpAddr>) -> String {
    resolve_client_ip(headers, peer, &trusted_proxies_from_env())
}

/// The TCP peer address recorded by `into_make_service_with_connect_info`, if any.
pub fn peer_addr(extensions: &axum::http::Extensions) -> Option<std::net::IpAddr> {
    extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|info| info.0.ip())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderMap;
    use axum::http::HeaderValue;

    fn test_state() -> AuthState {
        AuthState {
            key: vec![1; 32],
            accepted_keys: Arc::new(Vec::new()),
            ttl: Duration::from_secs(60),
            revoked: Arc::new(RwLock::new(HashSet::new())),
            login_limiter: Arc::new(RateLimiter::new()),
            repository: Arc::new(Mutex::new(None)),
        }
    }

    #[test]
    fn tokens_signed_with_an_accepted_older_key_still_verify() {
        let legacy = AuthState { key: vec![9; 32], ..test_state() };
        let migrated = AuthState { accepted_keys: Arc::new(vec![vec![9; 32]]), ..test_state() };
        let stranger = AuthState { key: vec![7; 32], ..test_state() };
        let old_capability = legacy.issue_player_capability("player-1", 0);
        assert!(migrated.verify_player_capability(&old_capability, "player-1", Some(0)));
        assert!(!stranger.verify_player_capability(&old_capability, "player-1", Some(0)));
        // New tokens are signed with the new key only.
        let new_capability = migrated.issue_player_capability("player-1", 0);
        assert!(!legacy.verify_player_capability(&new_capability, "player-1", Some(0)));
        assert!(migrated.verify(&migrated.issue_for("admin", "admin")));
        assert!(migrated.verify(&legacy.issue_for("admin", "admin")));
        let after_grace = AuthState { accepted_keys: Arc::new(Vec::new()), ..migrated.clone() };
        assert!(!after_grace.verify_player_capability(&old_capability, "player-1", Some(0)));
    }

    #[test]
    fn issue_and_verify_round_trip() {
        let s = test_state();
        let tok = s.issue_for("admin", "admin");
        assert!(s.verify(&tok), "freshly-issued token should verify");
    }

    #[test]
    fn step_up_cookie_is_only_emitted_over_https() {
        let state = test_state();
        assert!(state
            .step_up_cookie_value("admin", "server-update", false)
            .is_none());
        let secure = state
            .step_up_cookie_value("admin", "server-update", true)
            .expect("HTTPS should receive the step-up cookie");
        assert!(secure.contains("HttpOnly"));
        assert!(secure.contains("Secure"));
        assert!(AuthState::clear_step_up_cookie_value(false).is_none());
        assert!(AuthState::clear_step_up_cookie_value(true)
            .expect("HTTPS should clear the step-up cookie")
            .contains("Secure"));
    }

    #[test]
    fn player_capability_is_client_and_display_bound() {
        let state = test_state();
        let token = state.issue_player_capability("client-1", 0);
        assert!(state.verify_player_capability(&token, "client-1", Some(0)));
        assert_eq!(state.player_capability_display_index(&token, "client-1"), Some(0));
        assert!(state.verify_player_capability(&token, "client-1", None));
        assert!(!state.verify_player_capability(&token, "client-2", Some(0)));
        assert!(!state.verify_player_capability(&token, "client-1", Some(1)));
        assert!(!state.verify_player_capability("tampered", "client-1", Some(0)));
    }

    #[test]
    fn tampered_signature_fails_verify() {
        let s = test_state();
        let tok = s.issue_for("admin", "admin");
        // Flip the last char of the signature.
        let mut tampered: String = tok.clone();
        let last = tampered.pop().unwrap();
        let swapped = if last == 'A' { 'B' } else { 'A' };
        tampered.push(swapped);
        assert!(!s.verify(&tampered));
    }

    #[test]
    fn tampered_body_fails_verify() {
        let s = test_state();
        let tok = s.issue_for("admin", "admin");
        // Flip a character in the body portion.
        let parts: Vec<&str> = tok.split('.').collect();
        assert_eq!(parts.len(), 2);
        let body: String = parts[0].to_string();
        let mut chars: Vec<char> = body.chars().collect();
        let last = chars.pop().unwrap();
        chars.push(if last == 'A' { 'B' } else { 'A' });
        let new_body: String = chars.into_iter().collect();
        let tampered = format!("{}.{}", new_body, parts[1]);
        assert!(!s.verify(&tampered));
    }

    #[test]
    fn oversized_signed_tokens_are_rejected_before_decode() {
        let state = test_state();
        assert!(state
            .decode_signed_payload(&"x".repeat(MAX_SIGNED_TOKEN_BYTES + 1))
            .is_none());
    }

    #[test]
    fn oversized_revocations_are_not_retained() {
        let state = test_state();
        state.revoke(&"x".repeat(MAX_SIGNED_TOKEN_BYTES + 1));
        assert!(state.revoked.read().unwrap().is_empty());
    }

    #[test]
    fn malformed_token_fails_verify() {
        let s = test_state();
        for bad in ["", "no-dot", ".", "a.", ".b"] {
            assert!(!s.verify(bad), "should reject {:?}", bad);
        }
    }

    #[test]
    fn revoked_token_fails_verify() {
        let s = test_state();
        let tok = s.issue_for("admin", "admin");
        assert!(s.verify(&tok));
        s.revoke(&tok);
        assert!(!s.verify(&tok));
    }

    #[test]
    fn ttl_seconds_reflects_constructor() {
        let s = AuthState {
            key: vec![2; 32],
            accepted_keys: Arc::new(Vec::new()),
            ttl: Duration::from_secs(123),
            revoked: Arc::new(RwLock::new(HashSet::new())),
            login_limiter: Arc::new(RateLimiter::new()),
            repository: Arc::new(Mutex::new(None)),
        };
        assert_eq!(s.ttl_seconds(), 123);
    }

    #[test]
    fn extract_token_prefers_bearer_over_cookie() {
        let mut h = HeaderMap::new();
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer bearer-tok"),
        );
        h.insert(
            header::COOKIE,
            HeaderValue::from_static("signage_session=cookie-tok"),
        );
        assert_eq!(extract_token(&h).as_deref(), Some("bearer-tok"));
    }

    #[test]
    fn extract_token_falls_back_to_cookie() {
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            HeaderValue::from_static("signage_session=cookie-tok"),
        );
        assert_eq!(extract_token(&h).as_deref(), Some("cookie-tok"));
    }

    fn ip(value: &str) -> Option<std::net::IpAddr> {
        Some(value.parse().unwrap())
    }

    fn spoofed_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", HeaderValue::from_static("1.2.3.4"));
        headers.insert("x-forwarded-for", HeaderValue::from_static("5.6.7.8"));
        headers
    }

    #[test]
    fn client_ip_uses_the_socket_peer_and_ignores_headers_without_trusted_proxies() {
        assert_eq!(resolve_client_ip(&spoofed_headers(), ip("192.168.1.20"), &[]), "192.168.1.20");
        assert_eq!(resolve_client_ip(&HeaderMap::new(), None, &[]), "unknown");
    }

    #[test]
    fn client_ip_ignores_forwarded_headers_from_untrusted_peers() {
        let trusted = [TrustedNet::parse("10.0.0.0/8").unwrap()];
        assert_eq!(resolve_client_ip(&spoofed_headers(), ip("192.168.1.20"), &trusted), "192.168.1.20");
    }

    #[test]
    fn client_ip_honors_forwarded_headers_from_trusted_proxies() {
        let trusted = [TrustedNet::parse("10.0.0.0/8").unwrap(), TrustedNet::parse("::1").unwrap()];
        assert_eq!(resolve_client_ip(&spoofed_headers(), ip("10.1.2.3"), &trusted), "5.6.7.8");
        // Right-most untrusted hop wins, so a client cannot prepend a fake address.
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", HeaderValue::from_static("9.9.9.9, 203.0.113.7, 10.0.0.2"));
        assert_eq!(resolve_client_ip(&headers, ip("10.1.2.3"), &trusted), "203.0.113.7");
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", HeaderValue::from_static("203.0.113.9"));
        assert_eq!(resolve_client_ip(&headers, ip("::1"), &trusted), "203.0.113.9");
        assert_eq!(resolve_client_ip(&HeaderMap::new(), ip("10.1.2.3"), &trusted), "10.1.2.3");
    }

    #[test]
    fn failed_logins_lock_one_account_from_one_address_only() {
        let limiter = RateLimiter::new();
        let attacker = login_limit_key("192.168.1.50", Some("Admin"));
        for _ in 0..POLICY_AUTH_LOGIN.max_requests {
            assert_eq!(limiter.check(&attacker, POLICY_AUTH_LOGIN), Decision::Allow);
        }
        assert!(matches!(limiter.check(&attacker, POLICY_AUTH_LOGIN), Decision::Deny { .. }));
        // Same account from the admin's own workstation, and another account from the
        // attacker's address, are unaffected.
        assert_eq!(limiter.check(&login_limit_key("192.168.1.10", Some("admin")), POLICY_AUTH_LOGIN), Decision::Allow);
        assert_eq!(limiter.check(&login_limit_key("192.168.1.50", Some("tech")), POLICY_AUTH_LOGIN), Decision::Allow);
        // Usernames are case-insensitive and an empty name is the env admin.
        assert_eq!(login_limit_key("1.2.3.4", Some(" ADMIN ")), login_limit_key("1.2.3.4", None));
    }

    #[test]
    fn trusted_net_matching() {
        let net = TrustedNet::parse("192.168.0.0/16").unwrap();
        assert!(net.contains("192.168.44.1".parse().unwrap()));
        assert!(net.contains("::ffff:192.168.44.1".parse().unwrap()));
        assert!(!net.contains("192.169.0.1".parse().unwrap()));
        assert!(TrustedNet::parse("fd00::/8").unwrap().contains("fd12::1".parse().unwrap()));
        assert!(TrustedNet::parse("10.0.0.0/33").is_none());
        assert!(TrustedNet::parse("nonsense").is_none());
    }

    #[test]
    fn legacy_trusted_proxy_switch_trusts_only_loopback() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        std::env::remove_var("SIGNAGE_TRUSTED_PROXIES");
        std::env::set_var("SIGNAGE_TRUSTED_PROXY", "1");
        assert_eq!(client_ip(&spoofed_headers(), ip("127.0.0.1")), "5.6.7.8");
        assert_eq!(client_ip(&spoofed_headers(), ip("192.168.1.20")), "192.168.1.20");
        std::env::remove_var("SIGNAGE_TRUSTED_PROXY");
        assert_eq!(client_ip(&spoofed_headers(), ip("127.0.0.1")), "127.0.0.1");
    }

    #[test]
    fn addon_execution_approval_is_a_supported_step_up_scope() {
        assert!(AuthState::supported_step_up_scope("addon-execution-approval"));
    }

    #[test]
    fn password_hashes_use_argon2id_and_verify() {
        let hash = hash_password("correct horse battery staple");
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password("correct horse battery staple", &hash));
        assert!(!verify_password("wrong password", &hash));
        assert!(!password_hash_needs_upgrade(&hash));
    }

    #[test]
    fn legacy_sha256_password_hashes_still_verify_and_need_upgrade() {
        let salt = "legacy-test-salt";
        let mut hasher = Sha256::new();
        hasher.update(salt.as_bytes());
        hasher.update(b":");
        hasher.update(b"legacy-password");
        let legacy = format!("sha256:{salt}:{:x}", hasher.finalize());
        assert!(verify_password("legacy-password", &legacy));
        assert!(!verify_password("wrong password", &legacy));
        assert!(password_hash_needs_upgrade(&legacy));
    }

    #[test]
    fn malformed_password_hashes_fail_closed() {
        assert!(!verify_password("password", "sha256:not-a-valid-record"));
        assert!(!verify_password("password", "not-a-password-hash"));
    }

    #[tokio::test]
    async fn off_thread_verification_matches_the_blocking_one() {
        let hash = hash_password("pin-1234");
        assert!(verify_password_off_thread("pin-1234", &hash).await);
        assert!(!verify_password_off_thread("pin-9999", &hash).await);
    }

    #[test]
    fn extract_token_returns_none_when_missing() {
        let h = HeaderMap::new();
        assert_eq!(extract_token(&h), None);
    }
}
