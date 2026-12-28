//! Read-only maintenance mode.
//!
//! Desired state lives in Postgres (`server_runtime_state`, key
//! [`READ_ONLY_KEY`]) so it survives a restart. The running process keeps a
//! fast [`AtomicBool`] plus metadata behind an [`RwLock`]. HTTP writes and
//! background writer loops consult [`is_read_only`] / [`writes_paused`].

use crate::state_store::StateStore;
use axum::{
    extract::Request,
    http::{header, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};

pub const READ_ONLY_KEY: &str = "read_only_maintenance";
pub const RETRY_AFTER_SECS: &str = "30";
const MAX_REASON_CHARS: usize = 512;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static READ_ONLY: AtomicBool = AtomicBool::new(false);
static LOCAL_BACKUP_QUIESCE: AtomicBool = AtomicBool::new(false);
static REMOTE_BACKUP_QUIESCE: AtomicBool = AtomicBool::new(false);
static META: OnceLock<RwLock<MaintenanceMeta>> = OnceLock::new();

const BACKUP_LOCK_NAME: &str = ".consistent-backup.lock";
const BACKUP_ACK_NAME: &str = ".consistent-backup.ack";
const BACKUP_POLL_MS: u64 = 200;

#[cfg(test)]
pub(crate) static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct MaintenanceMeta {
    reason: Option<String>,
    since: Option<String>,
    updated_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaintenanceStatus {
    pub read_only: bool,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedReadOnly {
    enabled: bool,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    updated_by: Option<String>,
}

fn meta() -> &'static RwLock<MaintenanceMeta> {
    META.get_or_init(|| RwLock::new(MaintenanceMeta::default()))
}

fn sanitize_reason(reason: Option<&str>) -> Option<String> {
    let trimmed = reason?.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(
        trimmed
            .chars()
            .filter(|ch| !ch.is_control())
            .take(MAX_REASON_CHARS)
            .collect(),
    )
}

fn apply_memory(enabled: bool, meta_value: MaintenanceMeta) {
    {
        let mut guard = meta().write().unwrap_or_else(|error| error.into_inner());
        *guard = meta_value;
    }
    READ_ONLY.store(enabled, Ordering::SeqCst);
    ACTIVE.store(true, Ordering::SeqCst);
}

/// Fast process-wide check used by the HTTP guard and background loops.
/// Backup quiesce also reports read-only so writes pause for a consistent snapshot.
pub fn is_read_only() -> bool {
    maintenance_read_only() || backup_quiesce_active()
}

/// Admin-persisted read-only maintenance, independent of a backup snapshot.
pub fn maintenance_read_only() -> bool {
    ACTIVE.load(Ordering::SeqCst) && READ_ONLY.load(Ordering::SeqCst)
}

pub fn backup_quiesce_active() -> bool {
    LOCAL_BACKUP_QUIESCE.load(Ordering::SeqCst) || REMOTE_BACKUP_QUIESCE.load(Ordering::SeqCst)
}

/// Shared pause check for background writers.
pub fn writes_paused() -> bool {
    is_read_only()
}

fn backup_lock_path() -> std::path::PathBuf {
    crate::storage::signage_data_dir().join(BACKUP_LOCK_NAME)
}

fn backup_ack_path() -> std::path::PathBuf {
    crate::storage::signage_data_dir().join(BACKUP_ACK_NAME)
}

fn write_backup_marker(path: &std::path::Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create backup quiesce directory: {error}"))?;
    }
    std::fs::write(path, format!("{}\n", chrono::Utc::now().to_rfc3339()))
        .map_err(|error| format!("write {}: {error}", path.display()))
}

fn remove_backup_marker(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
}

fn backup_lock_present() -> bool {
    std::fs::symlink_metadata(backup_lock_path())
        .map(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
        .unwrap_or(false)
}

/// Observe a lock file written by this or another process (CLI backup).
/// Only the running server poller writes the ack file.
pub fn refresh_backup_quiesce_from_disk() {
    REMOTE_BACKUP_QUIESCE.store(backup_lock_present(), Ordering::SeqCst);
}

fn acknowledge_backup_lock_from_server() {
    let locked = backup_lock_present();
    REMOTE_BACKUP_QUIESCE.store(locked, Ordering::SeqCst);
    if locked {
        let _ = write_backup_marker(&backup_ack_path());
    } else if !LOCAL_BACKUP_QUIESCE.load(Ordering::SeqCst) {
        remove_backup_marker(&backup_ack_path());
    }
}

/// Enter backup quiesce in this process and publish the lock file so a running
/// server can pause writes. Does not persist admin read-only maintenance.
pub fn begin_backup_quiesce() -> Result<(), String> {
    LOCAL_BACKUP_QUIESCE.store(true, Ordering::SeqCst);
    write_backup_marker(&backup_lock_path())?;
    refresh_backup_quiesce_from_disk();
    Ok(())
}

/// Leave backup quiesce and remove the lock/ack files.
pub fn end_backup_quiesce() {
    LOCAL_BACKUP_QUIESCE.store(false, Ordering::SeqCst);
    remove_backup_marker(&backup_lock_path());
    remove_backup_marker(&backup_ack_path());
    REMOTE_BACKUP_QUIESCE.store(false, Ordering::SeqCst);
}

pub fn backup_ack_present() -> bool {
    std::fs::symlink_metadata(backup_ack_path())
        .map(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
        .unwrap_or(false)
}

/// Poll the lock file so a CLI `--backup-create` can pause a running server.
pub fn spawn_backup_quiesce_poller() {
    tokio::spawn(async move {
        let mut flushed_for_lock = false;
        loop {
            let locked = backup_lock_present();
            REMOTE_BACKUP_QUIESCE.store(locked, Ordering::SeqCst);
            if locked {
                if !flushed_for_lock {
                    if let Err(error) = crate::heartbeat_buffer::flush_on_shutdown().await {
                        log::warn!("heartbeat flush before backup snapshot failed: {error}");
                    } else {
                        flushed_for_lock = true;
                        acknowledge_backup_lock_from_server();
                    }
                } else {
                    acknowledge_backup_lock_from_server();
                }
            } else {
                flushed_for_lock = false;
                acknowledge_backup_lock_from_server();
            }
            tokio::time::sleep(std::time::Duration::from_millis(BACKUP_POLL_MS)).await;
        }
    });
}

pub fn status() -> MaintenanceStatus {
    let enabled = is_read_only();
    let guard = meta().read().unwrap_or_else(|error| error.into_inner());
    MaintenanceStatus {
        read_only: enabled,
        enabled,
        reason: guard.reason.clone(),
        since: guard.since.clone(),
        updated_by: guard.updated_by.clone(),
    }
}

/// Load persisted desired state at startup. A missing row means off. A
/// malformed row is logged and treated as off so a bad value cannot keep
/// the server from booting; an admin can set the flag again.
pub async fn load_from_store(store: &StateStore) -> Result<MaintenanceStatus, String> {
    match store.get_runtime_state(READ_ONLY_KEY).await? {
        None => {
            apply_memory(false, MaintenanceMeta::default());
        }
        Some((value_json, _updated_at)) => {
            match serde_json::from_str::<PersistedReadOnly>(&value_json) {
                Ok(parsed) => {
                    apply_memory(
                        parsed.enabled,
                        MaintenanceMeta {
                            reason: sanitize_reason(parsed.reason.as_deref()),
                            since: parsed.since.filter(|value| !value.trim().is_empty()),
                            updated_by: parsed.updated_by.filter(|value| !value.trim().is_empty()),
                        },
                    );
                }
                Err(error) => {
                    log::error!(
                        "read-only maintenance state is malformed; leaving the mode off: {error}"
                    );
                    apply_memory(false, MaintenanceMeta::default());
                }
            }
        }
    }
    Ok(status())
}

pub async fn set_read_only(
    store: &StateStore,
    enabled: bool,
    reason: Option<&str>,
    updated_by: Option<&str>,
) -> Result<MaintenanceStatus, String> {
    let now = chrono::Utc::now().to_rfc3339();
    let previous = status();
    let reason = sanitize_reason(reason).or_else(|| {
        if enabled {
            previous.reason.clone()
        } else {
            None
        }
    });
    let since = if enabled {
        previous.since.clone().or_else(|| Some(now.clone()))
    } else {
        None
    };
    let updated_by = updated_by
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let persisted = PersistedReadOnly {
        enabled,
        reason: reason.clone(),
        since: since.clone(),
        updated_by: updated_by.clone(),
    };
    let value_json = serde_json::to_string(&persisted)
        .map_err(|error| format!("serialize read-only maintenance state: {error}"))?;
    store
        .put_runtime_state(READ_ONLY_KEY, &value_json, &now)
        .await?;
    apply_memory(
        enabled,
        MaintenanceMeta {
            reason,
            since,
            updated_by,
        },
    );
    Ok(status())
}

fn is_client_path(path: &str, expected: &[&str]) -> bool {
    let Some(rest) = path.strip_prefix("/api/clients/") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('/').collect();
    parts.len() == expected.len() + 1 && !parts[0].is_empty() && parts[1..] == *expected
}

fn is_screenshot_post(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/clients/") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('/').collect();
    parts.len() == 2 && !parts[0].is_empty() && parts[1] == "screenshot"
}

/// Requests that stay available while read-only maintenance is on.
pub fn request_allowed(method: &Method, path: &str) -> bool {
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return true;
    }
    if *method != Method::POST {
        return false;
    }
    matches!(
        path,
        "/api/clients/register"
            | "/player.html"
            | "/api/auth/login"
            | "/api/auth/logout"
            | "/api/auth/step-up"
            | "/api/auth/step-up/clear"
            | "/api/setup"
            | "/api/setup/"
            | "/api/system/maintenance/read-only"
            | "/api/backups"
    ) || is_client_path(path, &["addons", "status"])
        || is_client_path(path, &["command", "ack"])
        || is_client_path(path, &["diagnostics-bundle"])
        || is_client_path(path, &["emergency-ack"])
        || path == "/api/emergency/alerts"
        || (path.starts_with("/api/emergency/alerts/") && path.ends_with("/clear"))
        || path == "/api/emergency/webhook"
        || (path.starts_with("/api/emergency/webhook/")
            && !path["/api/emergency/webhook/".len()..].contains('/'))
        || is_screenshot_post(path)
}

fn blocked_response() -> Response {
    let current = status();
    let mut body = serde_json::json!({
        "error": "maintenance_read_only",
        "maintenance": true,
        "read_only": true,
    });
    if let Some(reason) = current.reason {
        body["reason"] = serde_json::Value::String(reason);
    }
    if let Some(since) = current.since {
        body["since"] = serde_json::Value::String(since);
    }
    let mut response = (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response();
    response.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from_static(RETRY_AFTER_SECS),
    );
    response
}

pub async fn maintenance_guard(req: Request, next: Next) -> Response {
    if !writes_paused() {
        return next.run(req).await;
    }
    if request_allowed(req.method(), req.uri().path()) {
        return next.run(req).await;
    }
    blocked_response()
}

#[cfg(test)]
pub(crate) struct TestGuard {
    previous_active: bool,
    previous_read_only: bool,
    previous_meta: MaintenanceMeta,
}

#[cfg(test)]
impl TestGuard {
    pub(crate) fn activate() -> Self {
        let previous_meta = meta()
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let guard = Self {
            previous_active: ACTIVE.load(Ordering::SeqCst),
            previous_read_only: READ_ONLY.load(Ordering::SeqCst),
            previous_meta,
        };
        apply_memory(false, MaintenanceMeta::default());
        guard
    }

    pub(crate) fn enable(&self, reason: Option<&str>) {
        apply_memory(
            true,
            MaintenanceMeta {
                reason: sanitize_reason(reason),
                since: Some("2026-12-26T00:00:00Z".to_string()),
                updated_by: Some("test".to_string()),
            },
        );
    }

    pub(crate) fn disable(&self) {
        apply_memory(false, MaintenanceMeta::default());
    }
}

#[cfg(test)]
impl Drop for TestGuard {
    fn drop(&mut self) {
        apply_memory(self.previous_read_only, self.previous_meta.clone());
        ACTIVE.store(self.previous_active, Ordering::SeqCst);
        READ_ONLY.store(self.previous_read_only, Ordering::SeqCst);
        end_backup_quiesce();
    }
}

/// Reset in-memory state without touching Postgres. Used by persistence tests
/// that simulate a process restart.
#[cfg(test)]
pub(crate) fn reset_memory_for_test() {
    apply_memory(false, MaintenanceMeta::default());
    ACTIVE.store(false, Ordering::SeqCst);
    READ_ONLY.store(false, Ordering::SeqCst);
    end_backup_quiesce();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::RuntimeState;
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use ring::rand::SecureRandom;
    use serde_json::{json, Value};
    use tower::ServiceExt;

    fn pin_test_auth() {
        static PATH: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        let path = PATH.get_or_init(|| {
            let path = std::env::temp_dir().join(format!(
                "screentra-maint-signing-{}.key",
                std::process::id()
            ));
            if !path.exists() {
                let mut bytes = [0u8; 32];
                ring::rand::SystemRandom::new().fill(&mut bytes).unwrap();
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

    async fn session(repo: &crate::api::ClientRepository, username: &str, role: &str) -> String {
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

    async fn http(
        app: &axum::Router,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<&str>,
    ) -> (StatusCode, axum::http::HeaderMap, Value, String) {
        let mut req = Request::builder().method(method).uri(uri);
        if token.is_some() || body.is_some() {
            req = req.header("content-type", "application/json");
        }
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let res = app
            .clone()
            .oneshot(
                req.body(Body::from(body.unwrap_or("").to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        let text = String::from_utf8_lossy(&bytes).to_string();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, headers, value, text)
    }

    fn assert_blocked(status: StatusCode, headers: &axum::http::HeaderMap, body: &Value) {
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            headers
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok()),
            Some("30")
        );
        assert_eq!(body["error"], json!("maintenance_read_only"));
        assert_eq!(body["maintenance"], json!(true));
        assert_eq!(body["read_only"], json!(true));
    }

    #[test]
    fn allow_list_covers_reads_player_checkins_auth_and_the_toggle() {
        for method in [Method::GET, Method::HEAD, Method::OPTIONS] {
            assert!(request_allowed(&method, "/api/layouts"));
            assert!(request_allowed(&method, "/uploads/images/logo.png"));
            assert!(request_allowed(
                &method,
                "/api/addons/screentra.weather/public/now"
            ));
        }
        assert!(request_allowed(&Method::POST, "/api/clients/register"));
        assert!(request_allowed(
            &Method::POST,
            "/api/clients/kiosk-1/addons/status"
        ));
        assert!(request_allowed(
            &Method::POST,
            "/api/clients/kiosk-1/command/ack"
        ));
        assert!(request_allowed(
            &Method::POST,
            "/clients/kiosk-1/screenshot"
        ));
        assert!(request_allowed(&Method::POST, "/player.html"));
        assert!(request_allowed(&Method::POST, "/api/auth/login"));
        assert!(request_allowed(&Method::POST, "/api/auth/logout"));
        assert!(request_allowed(&Method::POST, "/api/emergency/webhook"));
        assert!(request_allowed(
            &Method::POST,
            "/api/emergency/webhook/ewh-1"
        ));
        assert!(request_allowed(&Method::POST, "/api/emergency/alerts"));
        assert!(request_allowed(&Method::POST, "/api/backups"));
        assert!(request_allowed(&Method::POST, "/api/setup"));
        assert!(request_allowed(
            &Method::POST,
            "/api/system/maintenance/read-only"
        ));
        assert!(!request_allowed(&Method::POST, "/api/layouts"));
        assert!(!request_allowed(&Method::PUT, "/api/layouts/one"));
        assert!(!request_allowed(&Method::PATCH, "/api/data/tables/t1"));
        assert!(!request_allowed(&Method::DELETE, "/api/files/images/a.png"));
        assert!(!request_allowed(&Method::POST, "/api/data/submit"));
        assert!(!request_allowed(&Method::POST, "/api/interactive/submit"));
        assert!(!request_allowed(
            &Method::POST,
            "/api/data/display/player/update"
        ));
        assert!(!request_allowed(
            &Method::POST,
            "/api/system/maintenance/purge-sessions"
        ));
    }

    #[tokio::test]
    async fn migration_0031_creates_server_runtime_state() {
        let store = crate::test_db::store().await;
        let exists: bool = store
            .db()
            .await
            .unwrap()
            .query_one(
                "SELECT EXISTS (
                    SELECT 1 FROM information_schema.tables
                    WHERE table_schema = current_schema() AND table_name = 'server_runtime_state'
                 )",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert!(exists, "server_runtime_state table missing");
        let versions: Vec<String> = store
            .db()
            .await
            .unwrap()
            .query(
                "SELECT version FROM schema_migrations ORDER BY version",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        assert!(versions
            .iter()
            .any(|version| version == "0031_server_runtime_state"));
    }

    #[tokio::test]
    async fn persisted_read_only_state_survives_reload() {
        let _lock = TEST_LOCK.lock().await;
        let db = crate::test_db::store().await;
        let store = StateStore::new(db);
        let _guard = TestGuard::activate();
        set_read_only(&store, true, Some("backup window"), Some("ada.admin"))
            .await
            .unwrap();
        assert!(is_read_only());
        reset_memory_for_test();
        assert!(!is_read_only(), "memory is cleared to simulate a restart");
        let loaded = load_from_store(&store).await.unwrap();
        assert!(loaded.read_only);
        assert!(loaded.enabled);
        assert_eq!(loaded.reason.as_deref(), Some("backup window"));
        assert_eq!(loaded.updated_by.as_deref(), Some("ada.admin"));
        assert!(loaded.since.is_some());
        set_read_only(&store, false, None, Some("ada.admin"))
            .await
            .unwrap();
        reset_memory_for_test();
        let loaded = load_from_store(&store).await.unwrap();
        assert!(!loaded.read_only);
        reset_memory_for_test();
    }

    #[tokio::test]
    async fn background_loops_share_the_read_only_pause_check() {
        let _lock = TEST_LOCK.lock().await;
        let guard = TestGuard::activate();
        assert!(!writes_paused());
        let mut skipped = 0;
        let mut ran = 0;
        for _ in 0..3 {
            if writes_paused() {
                skipped += 1;
            } else {
                ran += 1;
            }
        }
        assert_eq!((ran, skipped), (3, 0));
        guard.enable(Some("pause writers"));
        skipped = 0;
        ran = 0;
        for _ in 0..3 {
            if writes_paused() {
                skipped += 1;
            } else {
                ran += 1;
            }
        }
        assert_eq!((ran, skipped), (0, 3));
        guard.disable();
        assert!(!writes_paused());
    }

    #[tokio::test]
    async fn maintenance_guard_allows_reads_and_player_checkins_and_blocks_writes() {
        let _lock = TEST_LOCK.lock().await;
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let _app = crate::api::router(state.clone());
        let repo = state.client_repository();
        let admin = session(&repo, "maint-admin", "admin").await;
        let viewer = session(&repo, "maint-viewer", "viewer").await;
        let app = crate::api::router(state);
        let guard = TestGuard::activate();

        let (status, _, body, _) = http(&app, "GET", "/api/system/readiness", None, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["read_only"], json!(false));

        guard.enable(Some("cold standby"));

        let (status, _, body, _) = http(&app, "GET", "/api/system/readiness", None, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["status"], json!("ready"));
        assert_eq!(body["read_only"], json!(true));

        let (status, _, _, _) = http(&app, "GET", "/api/system/liveness", None, None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _, _) = http(&app, "HEAD", "/api/system/liveness", None, None).await;
        assert_ne!(status, StatusCode::SERVICE_UNAVAILABLE);
        let (status, _, _, _) = http(&app, "OPTIONS", "/api/layouts", None, None).await;
        assert_ne!(status, StatusCode::SERVICE_UNAVAILABLE);
        let (status, _, _, _) = http(&app, "GET", "/uploads/images/missing.png", None, None).await;
        assert_ne!(status, StatusCode::SERVICE_UNAVAILABLE);

        for path in [
            "/api/clients/register",
            "/api/clients/kiosk-1/addons/status",
            "/api/clients/kiosk-1/command/ack",
            "/clients/kiosk-1/screenshot",
            "/player.html",
            "/api/auth/login",
            "/api/auth/logout",
        ] {
            let (status, _, body, text) = http(&app, "POST", path, None, Some("{}")).await;
            assert_ne!(
                status,
                StatusCode::SERVICE_UNAVAILABLE,
                "{path} should stay available during read-only maintenance: {status} {text} {body}"
            );
        }

        let (status, headers, body, _) =
            http(&app, "POST", "/api/layouts", Some(&admin), Some("{}")).await;
        assert_blocked(status, &headers, &body);

        for path in [
            "/api/data/submit",
            "/api/interactive/submit",
            "/api/data/display/player/update",
        ] {
            let (status, headers, body, _) = http(&app, "POST", path, None, Some("{}")).await;
            assert_blocked(status, &headers, &body);
        }

        let (status, _, _, _) = http(&app, "GET", "/api/system/maintenance", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _, _, _) =
            http(&app, "GET", "/api/system/maintenance", Some(&viewer), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _, body, _) =
            http(&app, "GET", "/api/system/maintenance", Some(&admin), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["read_only"], json!(true));
        assert_eq!(body["enabled"], json!(true));
        assert_eq!(body["reason"], json!("cold standby"));

        let (status, _, _, _) = http(
            &app,
            "POST",
            "/api/system/maintenance/read-only",
            Some(&viewer),
            Some(r#"{"enabled":false}"#),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, _, body, _) = http(
            &app,
            "POST",
            "/api/system/maintenance/read-only",
            Some(&admin),
            Some(r#"{"enabled":false}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["read_only"], json!(false));
        assert!(!is_read_only());

        let (status, _, _, text) =
            http(&app, "POST", "/api/layouts", Some(&admin), Some("{}")).await;
        assert_ne!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "writes resume after maintenance is turned off: {status} {text}"
        );

        let events = repo.list_audit_events(20).await.unwrap();
        assert!(
            events.iter().any(|event| {
                event.event_type == "maintenance_read_only"
                    && event.actor.as_deref() == Some("maint-admin")
            }),
            "toggle must be audited: {events:?}"
        );
    }

    #[tokio::test]
    async fn toggling_read_only_on_is_admin_only_and_persists() {
        let _lock = TEST_LOCK.lock().await;
        pin_test_auth();
        let db = crate::test_db::store().await;
        let state = RuntimeState::postgres(db.clone());
        let _app = crate::api::router(state.clone());
        let repo = state.client_repository();
        let admin = session(&repo, "maint-admin-on", "admin").await;
        let app = crate::api::router(state);
        let _guard = TestGuard::activate();

        let (status, _, body, _) = http(
            &app,
            "POST",
            "/api/system/maintenance/read-only",
            Some(&admin),
            Some(r#"{"enabled":true,"reason":"hash migration"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["read_only"], json!(true));
        assert_eq!(body["reason"], json!("hash migration"));
        assert!(is_read_only());

        let store = StateStore::new(db);
        reset_memory_for_test();
        let loaded = load_from_store(&store).await.unwrap();
        assert!(loaded.enabled);
        assert_eq!(loaded.reason.as_deref(), Some("hash migration"));
        reset_memory_for_test();
    }
}
