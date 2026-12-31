//! Global visibility of the core Emergency admin page.
//!
//! The toggle lives in `server_runtime_state` under `show_emergency_page`.
//! Defaults are written only when the key is absent: fresh installs hide the
//! page, and the first upgrade that introduces the setting keeps it shown.
//! Later migrations, restarts, re-seeds, and installer steps must not overwrite
//! a stored value. Hiding the page does not stop CAP/NWS feeds, webhooks,
//! active alerts, or player overlays.

use axum::{
    extract::State,
    http::StatusCode,
    response::Json as AxumJson,
    Extension,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::ClientRepository;
use crate::emergency::{alert_is_active, load_alert_rows};
use crate::middleware::AuthenticatedPrincipal;

pub const SETTINGS_KEY: &str = "show_emergency_page";
#[cfg(test)]
pub const MIGRATION_SQL: &str = include_str!("../migrations/postgres/0047_show_emergency_page.sql");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmergencyPageStatus {
    pub enabled: bool,
    pub configured_cap_feeds: i64,
    pub configured_webhooks: i64,
    pub active_alert: bool,
}

impl EmergencyPageStatus {
    pub fn hide_warning(&self) -> bool {
        self.configured_cap_feeds > 0 || self.configured_webhooks > 0 || self.active_alert
    }

    pub fn to_json(&self) -> Value {
        json!({
            "show_emergency_page": self.enabled,
            "enabled": self.enabled,
            "configured_cap_feeds": self.configured_cap_feeds,
            "configured_webhooks": self.configured_webhooks,
            "active_alert": self.active_alert,
            "hide_warning": self.hide_warning(),
        })
    }
}

fn parse_enabled(value_json: &str) -> Option<bool> {
    let value: Value = serde_json::from_str(value_json).ok()?;
    if let Some(enabled) = value.get("enabled").and_then(Value::as_bool) {
        return Some(enabled);
    }
    value.as_bool()
}

fn encode_enabled(enabled: bool) -> String {
    json!({ "enabled": enabled }).to_string()
}

async fn stored_enabled(repository: &ClientRepository) -> Result<Option<bool>, String> {
    match repository
        .postgres_store()
        .get_server_runtime_state(SETTINGS_KEY)
        .await?
    {
        Some((json, _)) => Ok(parse_enabled(&json)),
        None => Ok(None),
    }
}

async fn existing_install(repository: &ClientRepository) -> Result<bool, String> {
    let db = repository.postgres_store();
    let client = db.db().await?;
    let users: i64 = client
        .query_one("SELECT COUNT(*) FROM users", &[])
        .await
        .map_err(|error| format!("count users: {error}"))?
        .get(0);
    if users > 0 {
        return Ok(true);
    }
    let emergency: i64 = client
        .query_one(
            "SELECT
                (SELECT COUNT(*) FROM emergency_alerts)
              + (SELECT COUNT(*) FROM emergency_webhooks)
              + (SELECT COUNT(*) FROM emergency_cap_feeds)",
            &[],
        )
        .await
        .map_err(|error| format!("count emergency configuration: {error}"))?
        .get(0);
    Ok(emergency > 0)
}

/// Write the default only when the setting is absent. Never updates a stored value.
pub async fn ensure_default(repository: &ClientRepository) -> Result<bool, String> {
    if let Some(enabled) = stored_enabled(repository).await? {
        return Ok(enabled);
    }
    let enabled = existing_install(repository).await?;
    repository
        .postgres_store()
        .insert_server_runtime_state_if_absent(
            SETTINGS_KEY,
            &encode_enabled(enabled),
            &Utc::now().to_rfc3339(),
        )
        .await?;
    stored_enabled(repository)
        .await?
        .ok_or_else(|| "show_emergency_page default was not stored".to_string())
}

pub async fn is_enabled(repository: &ClientRepository) -> Result<bool, String> {
    if let Some(enabled) = stored_enabled(repository).await? {
        return Ok(enabled);
    }
    ensure_default(repository).await
}

pub async fn save_enabled(repository: &ClientRepository, enabled: bool) -> Result<bool, String> {
    repository
        .postgres_store()
        .put_server_runtime_state(
            SETTINGS_KEY,
            &encode_enabled(enabled),
            &Utc::now().to_rfc3339(),
        )
        .await?;
    Ok(enabled)
}

async fn count_table(repository: &ClientRepository, table: &str) -> Result<i64, String> {
    let sql = match table {
        "emergency_cap_feeds" => "SELECT COUNT(*) FROM emergency_cap_feeds",
        "emergency_webhooks" => "SELECT COUNT(*) FROM emergency_webhooks",
        _ => return Err("unsupported emergency configuration table".to_string()),
    };
    repository
        .postgres_store()
        .db()
        .await?
        .query_one(sql, &[])
        .await
        .map(|row| row.get(0))
        .map_err(|error| format!("count {table}: {error}"))
}

async fn has_active_alert(repository: &ClientRepository) -> Result<bool, String> {
    let now = Utc::now().to_rfc3339();
    let alerts = load_alert_rows(repository).await?;
    Ok(alerts.iter().any(|alert| alert_is_active(alert, &now)))
}

pub async fn load_status(repository: &ClientRepository) -> Result<EmergencyPageStatus, String> {
    Ok(EmergencyPageStatus {
        enabled: is_enabled(repository).await?,
        configured_cap_feeds: count_table(repository, "emergency_cap_feeds").await?,
        configured_webhooks: count_table(repository, "emergency_webhooks").await?,
        active_alert: has_active_alert(repository).await?,
    })
}

pub async fn get_settings(
    State(repository): State<ClientRepository>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    let status = load_status(&repository)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".to_string()))?;
    Ok(AxumJson(status.to_json()))
}

#[derive(Debug, Deserialize)]
pub struct SettingsUpdate {
    #[serde(default)]
    pub show_emergency_page: Option<bool>,
}

pub async fn put_settings(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<AuthenticatedPrincipal>>,
    axum::Json(payload): axum::Json<SettingsUpdate>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    let Some(Extension(principal)) = principal else {
        return Err((StatusCode::UNAUTHORIZED, "Authentication required".to_string()));
    };
    if principal.role != "admin" {
        return Err((
            StatusCode::FORBIDDEN,
            "Only administrators can change the Emergency page setting".to_string(),
        ));
    }
    let Some(enabled) = payload.show_emergency_page else {
        return Err((
            StatusCode::BAD_REQUEST,
            "show_emergency_page is required".to_string(),
        ));
    };
    save_enabled(&repository, enabled)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".to_string()))?;
    let _ = repository
        .record_audit_event(
            Some(&principal.username),
            Some(&principal.role),
            "emergency_page_setting",
            Some(SETTINGS_KEY),
            "success",
            Some(if enabled {
                "Emergency page shown"
            } else {
                "Emergency page hidden"
            }),
            &Utc::now().to_rfc3339(),
        )
        .await;
    let status = load_status(&repository)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".to_string()))?;
    Ok(AxumJson(status.to_json()))
}

/// First-run setup may record the administrator's choice. An existing value is kept
/// unless the setup request explicitly sets the toggle.
pub async fn apply_setup_choice(
    repository: &ClientRepository,
    requested: Option<bool>,
) -> Result<bool, String> {
    if let Some(enabled) = requested {
        return save_enabled(repository, enabled).await;
    }
    ensure_default(repository).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use ring::rand::SecureRandom;
    use serde_json::Value;
    use tower::ServiceExt;

    fn pin_test_auth() {
        static PIN: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        PIN.get_or_init(|| {
            let path = std::env::temp_dir().join(format!(
                "screentra-emergency-page-test-signing-{}",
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
            std::env::set_var("SIGNAGE_SIGNING_KEY_FILE", path);
            std::env::set_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD", "1");
        });
    }

    async fn session(repo: &ClientRepository, username: &str, role: &str) -> String {
        let auth = crate::auth::AuthState::from_env();
        let token = auth.issue_for(username, role);
        let now = Utc::now().to_rfc3339();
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
                crate::interactive_data::DVal::i(Utc::now().timestamp() + 3600),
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
    ) -> (StatusCode, Value, String) {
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
        let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        let text = String::from_utf8_lossy(&bytes).to_string();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value, text)
    }

    async fn stored_json(repo: &ClientRepository) -> Option<String> {
        repo.postgres_store()
            .get_server_runtime_state(SETTINGS_KEY)
            .await
            .unwrap()
            .map(|(json, _)| json)
    }

    async fn reseed(repo: &ClientRepository, url: &str) {
        crate::postgres::apply_initial_schema_at(url)
            .await
            .expect("re-run migrations");
        repo.postgres_store()
            .db()
            .await
            .unwrap()
            .batch_execute(MIGRATION_SQL)
            .await
            .expect("re-apply setting migration SQL");
        ensure_default(repo).await.expect("re-seed default");
    }

    #[tokio::test]
    async fn fresh_install_defaults_emergency_page_off() {
        let repo = crate::test_db::repo().await;
        assert_eq!(stored_enabled(&repo).await.unwrap(), Some(false));
        assert!(!is_enabled(&repo).await.unwrap());
        let status = load_status(&repo).await.unwrap();
        assert!(!status.enabled);
        assert!(!status.hide_warning());
    }

    #[tokio::test]
    async fn upgrade_defaults_emergency_page_on() {
        let url = crate::test_db::empty_url().await;
        crate::test_db::apply_migrations_through(&url, "0046_camera_widget_rtsp")
            .await
            .expect("migrate through 0046");
        let store = crate::postgres::PostgresStore::connect_url(&url)
            .await
            .expect("open upgrade db");
        store
            .db()
            .await
            .unwrap()
            .execute(
                "INSERT INTO users (id, username, display_name, role, password_hash, active, created_at, updated_at)
                 VALUES ('user-1', 'ada.admin', 'Ada', 'admin', 'hash', true, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
                &[],
            )
            .await
            .unwrap();
        crate::postgres::apply_initial_schema_at(&url)
            .await
            .expect("apply 0047");
        let repo = ClientRepository::Postgres(std::sync::Arc::new(store));
        assert_eq!(stored_enabled(&repo).await.unwrap(), Some(true));
        assert!(is_enabled(&repo).await.unwrap());
    }

    #[tokio::test]
    async fn upgrade_restart_and_reseed_preserve_user_set_on_and_off() {
        let url = crate::test_db::fresh_url().await;
        let store = crate::postgres::PostgresStore::connect_url(&url)
            .await
            .expect("open");
        let repo = ClientRepository::Postgres(std::sync::Arc::new(store));

        save_enabled(&repo, true).await.unwrap();
        reseed(&repo, &url).await;
        assert_eq!(stored_enabled(&repo).await.unwrap(), Some(true));
        assert!(stored_json(&repo).await.unwrap().contains("true"));

        save_enabled(&repo, false).await.unwrap();
        reseed(&repo, &url).await;
        assert_eq!(stored_enabled(&repo).await.unwrap(), Some(false));
        assert!(stored_json(&repo).await.unwrap().contains("false"));

        // A later restart of an upgraded install that already stored off stays off.
        let upgrade_url = crate::test_db::empty_url().await;
        crate::test_db::apply_migrations_through(&upgrade_url, "0046_camera_widget_rtsp")
            .await
            .unwrap();
        let upgrade_store = crate::postgres::PostgresStore::connect_url(&upgrade_url)
            .await
            .unwrap();
        upgrade_store
            .db()
            .await
            .unwrap()
            .execute(
                "INSERT INTO users (id, username, display_name, role, password_hash, active, created_at, updated_at)
                 VALUES ('user-2', 'upgrade.admin', 'Upgrade', 'admin', 'hash', true, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
                &[],
            )
            .await
            .unwrap();
        crate::postgres::apply_initial_schema_at(&upgrade_url)
            .await
            .unwrap();
        let upgrade_repo = ClientRepository::Postgres(std::sync::Arc::new(upgrade_store));
        assert_eq!(stored_enabled(&upgrade_repo).await.unwrap(), Some(true));
        save_enabled(&upgrade_repo, false).await.unwrap();
        reseed(&upgrade_repo, &upgrade_url).await;
        assert_eq!(stored_enabled(&upgrade_repo).await.unwrap(), Some(false));
        save_enabled(&upgrade_repo, true).await.unwrap();
        reseed(&upgrade_repo, &upgrade_url).await;
        assert_eq!(stored_enabled(&upgrade_repo).await.unwrap(), Some(true));
    }

    #[tokio::test]
    async fn only_admins_can_toggle_the_setting() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        let admin = session(&repo, "ada.admin", "admin").await;
        let operator = session(&repo, "owen.ops", "operator").await;
        let viewer = session(&repo, "vic.view", "viewer").await;
        let app = crate::api::router(state);

        let (status, body, _) = http(&app, "GET", "/api/settings", Some(&viewer), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["show_emergency_page"], false);

        let (status, _, text) = http(
            &app,
            "PUT",
            "/api/settings",
            Some(&operator),
            Some(r#"{"show_emergency_page":true}"#),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");

        let (status, _, text) = http(
            &app,
            "PUT",
            "/api/settings",
            Some(&viewer),
            Some(r#"{"show_emergency_page":true}"#),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");

        let (status, body, text) = http(
            &app,
            "PUT",
            "/api/settings",
            Some(&admin),
            Some(r#"{"show_emergency_page":true}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(body["show_emergency_page"], true);
        assert!(is_enabled(&repo).await.unwrap());
    }

    #[tokio::test]
    async fn hidden_page_does_not_relax_emergency_api_permissions_or_delivery() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        save_enabled(&repo, false).await.unwrap();
        let admin = session(&repo, "ada.admin", "admin").await;
        let operator = session(&repo, "owen.ops", "operator").await;
        let viewer = session(&repo, "vic.view", "viewer").await;
        let app = crate::api::router(state.clone());

        let (status, _, text) = http(&app, "GET", "/api/emergency/alerts", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");

        let (status, _, text) = http(
            &app,
            "POST",
            "/api/emergency/alerts",
            Some(&viewer),
            Some(r#"{"template":"lockdown"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");

        let (status, body, text) = http(
            &app,
            "POST",
            "/api/emergency/alerts",
            Some(&operator),
            Some(r#"{"template":"lockdown"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(body["title"], "LOCKDOWN");

        let (status, body, text) = http(&app, "GET", "/api/emergency/alerts", Some(&viewer), None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(body["winning"]["title"], "LOCKDOWN");

        let delivery = crate::emergency::winning_delivery_for(&repo, "player-any", Some(0))
            .await
            .unwrap()
            .expect("active alert still delivers while the page is hidden");
        assert_eq!(delivery.title, "LOCKDOWN");
        let status = load_status(&repo).await.unwrap();
        assert!(!status.enabled);
        assert!(status.active_alert);

        let (status, _, text) = http(
            &app,
            "GET",
            "/api/emergency/webhooks",
            Some(&operator),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
        let (status, _, text) = http(&app, "GET", "/api/emergency/webhooks", Some(&admin), None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
    }

    #[tokio::test]
    async fn settings_warn_when_feeds_or_webhooks_are_configured() {
        let repo = crate::test_db::repo().await;
        let now = Utc::now().to_rfc3339();
        repo.postgres_store()
            .db()
            .await
            .unwrap()
            .execute(
                "INSERT INTO emergency_cap_feeds (id, name, kind, enabled, poll_interval_seconds, min_severity, auto_clear, allow_test, created_at)
                 VALUES ('cap-1', 'County CAP', 'nws', true, 60, 'Severe', true, false, $1)",
                &[&now],
            )
            .await
            .unwrap();
        repo.postgres_store()
            .db()
            .await
            .unwrap()
            .execute(
                "INSERT INTO emergency_webhooks (id, name, secret_ciphertext, enabled, allowed_actions, allow_clear_any, default_target_scope, max_priority, created_at)
                 VALUES ('hook-1', 'Lobby panel', 'cipher', true, '[\"trigger\"]', false, 'all', 100, $1)",
                &[&now],
            )
            .await
            .unwrap();
        let status = load_status(&repo).await.unwrap();
        assert_eq!(status.configured_cap_feeds, 1);
        assert_eq!(status.configured_webhooks, 1);
        assert!(status.hide_warning());
        let json = status.to_json();
        assert_eq!(json["hide_warning"], true);
        assert_eq!(json["configured_cap_feeds"], 1);
        assert_eq!(json["configured_webhooks"], 1);
    }

    #[tokio::test]
    async fn setup_status_exposes_fresh_install_default_off() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let app = crate::api::router(state);
        let (status, body, text) = http(&app, "GET", "/api/setup/status", None, None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(body["setup_required"], true);
        assert_eq!(body["show_emergency_page"], false);
    }

    #[tokio::test]
    async fn setup_can_enable_the_emergency_page() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        let app = crate::api::router(state);
        let (status, body, text) = http(
            &app,
            "POST",
            "/api/setup",
            None,
            Some(r#"{"username":"first.admin","display_name":"First","password":"long-enough-password","show_emergency_page":true}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(body["setup_required"], false);
        assert!(is_enabled(&repo).await.unwrap());
        repo.postgres_store()
            .db()
            .await
            .unwrap()
            .batch_execute(MIGRATION_SQL)
            .await
            .unwrap();
        ensure_default(&repo).await.unwrap();
        assert!(is_enabled(&repo).await.unwrap());
    }
}
