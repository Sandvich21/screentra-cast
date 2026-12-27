//! In-process cluster hooks for a future compiled-in HA add-on.
//!
//! The paid add-on is compiled into core, like the e-sign bridge
//! (`src/esign_bridge`): a signed package or license flag decides whether a
//! real implementation is registered at startup. Until then every process
//! uses [`NoopClusterHooks`], whose observe methods are empty and whose
//! write-state methods drive the Phase 1 read-only maintenance flag.
//!
//! This is a Rust trait boundary, not an IPC or HTTP protocol.

use crate::maintenance::MaintenanceStatus;
use crate::state_store::StateStore;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

/// Maximum `failed_servers` entries accepted from one check-in.
pub const MAX_FAILED_SERVERS: usize = 16;
/// Maximum length of one `failed_servers` URL or host string.
pub const MAX_FAILED_SERVER_CHARS: usize = 2048;

static HOOKS: OnceLock<Arc<dyn ClusterHooks>> = OnceLock::new();
static NOOP: OnceLock<Arc<dyn ClusterHooks>> = OnceLock::new();

/// Boxed future used so [`ClusterHooks`] stays object-safe (`dyn ClusterHooks`).
pub type HookFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Client identity passed to [`ClusterHooks::on_checkin_response`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckinClientContext {
    pub client_id: String,
    pub enrolled: bool,
    pub client_agent: bool,
    pub site: Option<String>,
    pub building: Option<String>,
}

/// Heartbeat payload observed by [`ClusterHooks::on_heartbeat`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatReport {
    pub hostname: Option<String>,
    pub address: Option<String>,
    pub role: Option<String>,
    pub version: Option<String>,
    pub uptime_seconds: Option<u64>,
    pub cpu_usage: Option<f32>,
    pub cpu_temp: Option<f32>,
    pub memory_used: Option<u64>,
    pub memory_total: Option<u64>,
    pub disk_used: Option<u64>,
    pub disk_total: Option<u64>,
    pub active_layout_id: Option<String>,
    pub display_count: usize,
    pub client_agent: bool,
    pub failed_servers: Vec<String>,
}

/// In-process hooks a compiled-in cluster add-on implements.
///
/// Observe methods default to no-ops. Write-state methods default to the
/// Phase 1 maintenance flag (`server_runtime_state` plus in-memory state).
pub trait ClusterHooks: Send + Sync {
    /// Mutate the `POST /api/clients/register` JSON body. An implementation
    /// may inject an ordered `"servers"` list, apply site-aware routing, or
    /// override `next_checkin_seconds`.
    fn on_checkin_response(&self, client: &CheckinClientContext, response: &mut Value) {
        let _ = (client, response);
    }

    /// Ordered player HTTPS origins for a PAKE adoption payload.
    ///
    /// `None` keeps the standalone list (`[primary]` plus any extra URLs the
    /// adopter already collected). A cluster add-on may return a site-aware
    /// ordered list for `(client_id, site, building)`.
    fn adoption_servers(
        &self,
        client_id: &str,
        site: Option<&str>,
        building: Option<&str>,
        servers: &[String],
    ) -> Option<Vec<String>> {
        let _ = (client_id, site, building, servers);
        None
    }

    /// Observe an accepted client check-in and its health/metrics report.
    fn on_heartbeat(&self, client_id: &str, received_at: DateTime<Utc>, report: &HeartbeatReport) {
        let _ = (client_id, received_at, report);
    }

    /// Observe a check-in that reports one or more unreachable servers.
    fn on_primary_unreachable_report(
        &self,
        client_id: &str,
        received_at: DateTime<Utc>,
        failed_servers: &[String],
    ) {
        let _ = (client_id, received_at, failed_servers);
    }

    /// Put this node into read-only maintenance with `reason`.
    fn set_read_only<'a>(
        &'a self,
        store: &'a StateStore,
        reason: Option<&'a str>,
    ) -> HookFuture<'a, Result<MaintenanceStatus, String>> {
        Box::pin(async move {
            crate::maintenance::set_read_only(store, true, reason, Some("cluster")).await
        })
    }

    /// Promote this node back to writable by leaving read-only maintenance.
    fn promote<'a>(
        &'a self,
        store: &'a StateStore,
    ) -> HookFuture<'a, Result<MaintenanceStatus, String>> {
        Box::pin(async move {
            crate::maintenance::set_read_only(store, false, None, Some("cluster")).await
        })
    }
}

/// Zero-overhead default used when no cluster add-on is registered.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopClusterHooks;

impl ClusterHooks for NoopClusterHooks {}

fn noop_hooks() -> Arc<dyn ClusterHooks> {
    NOOP.get_or_init(|| Arc::new(NoopClusterHooks)).clone()
}

/// Register the process-wide implementation. Call once at startup.
///
/// Returns `Err` with the provided hooks when a registration already exists.
pub fn register_cluster_hooks(hooks: Arc<dyn ClusterHooks>) -> Result<(), Arc<dyn ClusterHooks>> {
    HOOKS.set(hooks)
}

/// Registered implementation, or the static [`NoopClusterHooks`] when none
/// has been registered.
pub fn cluster_hooks() -> Arc<dyn ClusterHooks> {
    HOOKS.get().cloned().unwrap_or_else(noop_hooks)
}

/// Drop empty entries, trim, and cap count/length so a check-in cannot
/// inflate hook work with an unbounded list.
pub fn normalize_failed_servers(values: &[String]) -> Vec<String> {
    values
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .chars()
                .filter(|ch| !ch.is_control())
                .take(MAX_FAILED_SERVER_CHARS)
                .collect::<String>()
        })
        .filter(|value| !value.is_empty())
        .take(MAX_FAILED_SERVERS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use ring::rand::SecureRandom;
    use serde_json::json;
    use std::sync::Mutex;
    use tower::ServiceExt;

    #[derive(Default)]
    struct RecordingHooks {
        heartbeats: Mutex<Vec<(String, HeartbeatReport)>>,
        unreachable: Mutex<Vec<(String, Vec<String>)>>,
        checkins: Mutex<Vec<CheckinClientContext>>,
        inject_servers: bool,
        override_checkin_seconds: Option<u64>,
    }

    impl ClusterHooks for RecordingHooks {
        fn on_checkin_response(&self, client: &CheckinClientContext, response: &mut Value) {
            self.checkins
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(client.clone());
            if self.inject_servers {
                response["servers"] = json!(["https://primary.example", "https://standby.example"]);
            }
            if let Some(seconds) = self.override_checkin_seconds {
                response["next_checkin_seconds"] = json!(seconds);
            }
        }

        fn on_heartbeat(
            &self,
            client_id: &str,
            _received_at: DateTime<Utc>,
            report: &HeartbeatReport,
        ) {
            self.heartbeats
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push((client_id.to_string(), report.clone()));
        }

        fn on_primary_unreachable_report(
            &self,
            client_id: &str,
            _received_at: DateTime<Utc>,
            failed_servers: &[String],
        ) {
            self.unreachable
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push((client_id.to_string(), failed_servers.to_vec()));
        }
    }

    fn pin_test_auth() {
        static PATH: OnceLock<std::path::PathBuf> = OnceLock::new();
        let path = PATH.get_or_init(|| {
            let path = std::env::temp_dir().join(format!(
                "screentra-cluster-hooks-signing-{}.key",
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

    async fn register_http(
        app: &axum::Router,
        client_id: &str,
        token: &str,
        extra: Value,
    ) -> (StatusCode, Value) {
        let mut payload = json!({
            "client_id": client_id,
            "hostname": format!("Player {client_id}"),
            "address": "10.0.0.8",
            "client_agent": true,
            "client_auth_token": token,
            "version": "0.1.22",
            "cpu_usage": 11.5,
            "uptime_seconds": 20,
            "displays": [{
                "display_index": 0,
                "connector": "HDMI-A-1",
                "label": "Main",
                "width": 1920,
                "height": 1080,
                "refresh_rate": 60.0,
                "enabled": true
            }]
        });
        if let Some(object) = extra.as_object() {
            for (key, value) in object {
                payload[key] = value.clone();
            }
        }
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/clients/register")
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    #[test]
    fn noop_hooks_leave_checkin_json_unchanged() {
        let hooks = NoopClusterHooks;
        let client = CheckinClientContext {
            client_id: "kiosk-1".into(),
            enrolled: true,
            client_agent: true,
            site: None,
            building: None,
        };
        let mut response = json!({
            "id": "kiosk-1",
            "theme": "dark",
            "next_checkin_seconds": 30
        });
        let before = response.clone();
        hooks.on_checkin_response(&client, &mut response);
        assert_eq!(response, before);
        hooks.on_heartbeat(
            "kiosk-1",
            Utc::now(),
            &HeartbeatReport {
                hostname: None,
                address: None,
                role: None,
                version: None,
                uptime_seconds: None,
                cpu_usage: None,
                cpu_temp: None,
                memory_used: None,
                memory_total: None,
                disk_used: None,
                disk_total: None,
                active_layout_id: None,
                display_count: 0,
                client_agent: true,
                failed_servers: Vec::new(),
            },
        );
        hooks.on_primary_unreachable_report(
            "kiosk-1",
            Utc::now(),
            &["https://primary.example".into()],
        );
    }

    #[test]
    fn cluster_hooks_falls_back_to_noop_when_unregistered() {
        let hooks = cluster_hooks();
        let client = CheckinClientContext {
            client_id: "kiosk-2".into(),
            enrolled: false,
            client_agent: true,
            site: None,
            building: None,
        };
        let mut response = json!({"next_checkin_seconds": 24});
        hooks.on_checkin_response(&client, &mut response);
        assert_eq!(response["next_checkin_seconds"], json!(24));
        assert!(response.get("servers").is_none());
    }

    #[test]
    fn normalize_failed_servers_drops_empty_and_caps_length() {
        let values = vec![
            "  ".into(),
            "https://a.example".into(),
            "".into(),
            "https://b.example".into(),
        ];
        assert_eq!(
            normalize_failed_servers(&values),
            vec![
                "https://a.example".to_string(),
                "https://b.example".to_string()
            ]
        );
        let too_many: Vec<String> = (0..20).map(|i| format!("https://s{i}.example")).collect();
        assert_eq!(
            normalize_failed_servers(&too_many).len(),
            MAX_FAILED_SERVERS
        );
    }

    #[tokio::test]
    async fn default_noop_register_response_and_maintenance_are_unchanged() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        let _maint = crate::maintenance::TestGuard::activate();

        let state = crate::test_db::runtime_state().await;
        let app = crate::api::router(state);
        let token = "n".repeat(32);
        let client_id = format!("cluster-noop-{}", uuid::Uuid::new_v4().simple());

        let (status, body) = register_http(&app, &client_id, &token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["id"], json!(client_id));
        assert!(body.get("theme").is_some());
        assert!(body["next_checkin_seconds"].as_u64().is_some());
        assert!(
            body.get("servers").is_none(),
            "standalone register omits servers when neither SIGNAGE_PUBLIC_URL nor a request origin is available: {body}"
        );
        assert!(!crate::maintenance::maintenance_read_only());

        let (status, omitted) = register_http(&app, &client_id, &token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{omitted}");
        let (status, empty) =
            register_http(&app, &client_id, &token, json!({"failed_servers": []})).await;
        assert_eq!(status, StatusCode::OK, "{empty}");
        assert!(!crate::maintenance::is_read_only());
    }

    #[tokio::test]
    async fn mock_hooks_observe_write_through_and_buffered_heartbeats() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let _hb_lock = crate::heartbeat_buffer::TEST_LOCK.lock().await;
        crate::heartbeat_buffer::reset_for_test();

        let recorder = Arc::new(RecordingHooks::default());
        let state = crate::test_db::runtime_state()
            .await
            .with_cluster_hooks(recorder.clone());
        let app = crate::api::router(state);
        let token = "w".repeat(32);
        let client_id = format!("cluster-hb-{}", uuid::Uuid::new_v4().simple());

        let (status, first) = register_http(&app, &client_id, &token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{first}");
        {
            let seen = recorder.heartbeats.lock().unwrap();
            assert_eq!(seen.len(), 1, "write-through check-in must notify hooks");
            assert_eq!(seen[0].0, client_id);
            assert_eq!(seen[0].1.version.as_deref(), Some("0.1.22"));
            assert_eq!(seen[0].1.display_count, 1);
        }

        let (status, second) = register_http(
            &app,
            &client_id,
            &token,
            json!({"cpu_usage": 44.0, "uptime_seconds": 80}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{second}");
        let seen = recorder.heartbeats.lock().unwrap();
        assert_eq!(
            seen.len(),
            2,
            "buffered steady-state check-in must also notify hooks"
        );
        assert_eq!(seen[1].1.cpu_usage, Some(44.0));
        assert!(recorder.unreachable.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn mock_hooks_receive_unreachable_report_only_when_failed_servers_are_present() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();

        let recorder = Arc::new(RecordingHooks::default());
        let state = crate::test_db::runtime_state()
            .await
            .with_cluster_hooks(recorder.clone());
        let app = crate::api::router(state);
        let token = "f".repeat(32);
        let client_id = format!("cluster-fail-{}", uuid::Uuid::new_v4().simple());

        let (status, omitted) = register_http(&app, &client_id, &token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{omitted}");
        assert!(recorder.unreachable.lock().unwrap().is_empty());

        let (status, empty) =
            register_http(&app, &client_id, &token, json!({"failed_servers": []})).await;
        assert_eq!(status, StatusCode::OK, "{empty}");
        assert!(recorder.unreachable.lock().unwrap().is_empty());

        let failed = json!({"failed_servers": ["https://primary.example", "https://old.example"]});
        let (status, reported) = register_http(&app, &client_id, &token, failed).await;
        assert_eq!(status, StatusCode::OK, "{reported}");
        let reports = recorder.unreachable.lock().unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].0, client_id);
        assert_eq!(
            reports[0].1,
            vec![
                "https://primary.example".to_string(),
                "https://old.example".to_string()
            ]
        );
        assert_eq!(recorder.heartbeats.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn mock_hooks_can_inject_servers_and_override_next_checkin_seconds() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();

        let recorder = Arc::new(RecordingHooks {
            inject_servers: true,
            override_checkin_seconds: Some(12),
            ..RecordingHooks::default()
        });
        let state = crate::test_db::runtime_state()
            .await
            .with_cluster_hooks(recorder);
        let app = crate::api::router(state);
        let token = "s".repeat(32);
        let client_id = format!("cluster-resp-{}", uuid::Uuid::new_v4().simple());

        let (status, body) = register_http(&app, &client_id, &token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["servers"],
            json!(["https://primary.example", "https://standby.example"])
        );
        assert_eq!(body["next_checkin_seconds"], json!(12));
        assert_eq!(body["id"], json!(client_id));
    }

    #[tokio::test]
    async fn set_read_only_and_promote_toggle_maintenance_and_runtime_state() {
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        let _maint = crate::maintenance::TestGuard::activate();
        let db = crate::test_db::store().await;
        let store = StateStore::new(db);
        let hooks = cluster_hooks();

        let enabled = hooks
            .set_read_only(&store, Some("cluster fence"))
            .await
            .unwrap();
        assert!(enabled.read_only);
        assert!(enabled.enabled);
        assert_eq!(enabled.reason.as_deref(), Some("cluster fence"));
        assert!(crate::maintenance::maintenance_read_only());
        assert!(crate::maintenance::is_read_only());

        let persisted = store
            .get_runtime_state(crate::maintenance::READ_ONLY_KEY)
            .await
            .unwrap()
            .expect("server_runtime_state row");
        let parsed: Value = serde_json::from_str(&persisted.0).unwrap();
        assert_eq!(parsed["enabled"], json!(true));
        assert_eq!(parsed["reason"], json!("cluster fence"));

        crate::maintenance::reset_memory_for_test();
        assert!(!crate::maintenance::maintenance_read_only());
        let loaded = crate::maintenance::load_from_store(&store).await.unwrap();
        assert!(loaded.enabled);
        assert_eq!(loaded.reason.as_deref(), Some("cluster fence"));

        let promoted = hooks.promote(&store).await.unwrap();
        assert!(!promoted.read_only);
        assert!(!promoted.enabled);
        assert!(!crate::maintenance::maintenance_read_only());

        let persisted = store
            .get_runtime_state(crate::maintenance::READ_ONLY_KEY)
            .await
            .unwrap()
            .expect("server_runtime_state row after promote");
        let parsed: Value = serde_json::from_str(&persisted.0).unwrap();
        assert_eq!(parsed["enabled"], json!(false));

        crate::maintenance::reset_memory_for_test();
        let loaded = crate::maintenance::load_from_store(&store).await.unwrap();
        assert!(!loaded.enabled);
        crate::maintenance::reset_memory_for_test();
    }

    struct EnvRestore {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvRestore {
        fn set(key: &'static str, value: Option<&str>) -> Self {
            let previous = std::env::var_os(key);
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
            Self { key, previous }
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            unsafe {
                match self.previous.take() {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    async fn register_http_with_headers(
        app: &axum::Router,
        client_id: &str,
        token: &str,
        extra: Value,
        headers: &[(&str, &str)],
    ) -> (StatusCode, Value) {
        let mut payload = json!({
            "client_id": client_id,
            "hostname": format!("Player {client_id}"),
            "address": "10.0.0.8",
            "client_agent": true,
            "client_auth_token": token,
            "version": "0.1.22",
            "displays": [{
                "display_index": 0,
                "connector": "HDMI-A-1",
                "label": "Main",
                "width": 1920,
                "height": 1080,
                "refresh_rate": 60.0,
                "enabled": true
            }]
        });
        if let Some(object) = extra.as_object() {
            for (key, value) in object {
                payload[key] = value.clone();
            }
        }
        let mut builder = Request::builder()
            .method("POST")
            .uri("/api/clients/register")
            .header("content-type", "application/json");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let response = app
            .clone()
            .oneshot(builder.body(Body::from(payload.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    #[test]
    fn advertised_server_urls_require_https_except_loopback() {
        assert_eq!(
            crate::api::normalize_advertised_server_url("https://Signage.Example:3000/"),
            Some("https://signage.example:3000".into())
        );
        assert_eq!(
            crate::api::normalize_advertised_server_url("http://127.0.0.1:3000"),
            Some("http://127.0.0.1:3000".into())
        );
        assert_eq!(
            crate::api::normalize_advertised_server_url("http://localhost"),
            Some("http://localhost".into())
        );
        assert_eq!(
            crate::api::normalize_advertised_server_url("https://[::1]:3000"),
            Some("https://[::1]:3000".into())
        );
        assert!(crate::api::normalize_advertised_server_url("http://signage.example").is_none());
        assert!(crate::api::normalize_advertised_server_url("https://user:pass@signage.example").is_none());
        assert!(crate::api::normalize_advertised_server_url("https://signage.example/path").is_none());
        assert!(crate::api::normalize_advertised_server_url("ftp://signage.example").is_none());
        assert!(crate::api::normalize_advertised_server_url("not a url").is_none());
    }

    #[tokio::test]
    async fn standalone_register_uses_signage_public_url_for_servers() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let _public = EnvRestore::set("SIGNAGE_PUBLIC_URL", Some("https://public.example:3443/"));
        let _tls = EnvRestore::set("SIGNAGE_TLS", None);

        let state = crate::test_db::runtime_state().await;
        let app = crate::api::router(state);
        let token = "p".repeat(32);
        let client_id = format!("servers-public-{}", uuid::Uuid::new_v4().simple());

        let (status, body) = register_http_with_headers(
            &app,
            &client_id,
            &token,
            json!({}),
            &[("host", "ignored.example:3000")],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["servers"], json!(["https://public.example:3443"]));
    }

    #[tokio::test]
    async fn standalone_register_falls_back_to_request_origin() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let _public = EnvRestore::set("SIGNAGE_PUBLIC_URL", None);
        let _tls = EnvRestore::set("SIGNAGE_TLS", None);

        let state = crate::test_db::runtime_state().await;
        let app = crate::api::router(state);
        let token = "o".repeat(32);
        let client_id = format!("servers-origin-{}", uuid::Uuid::new_v4().simple());

        let (status, body) = register_http_with_headers(
            &app,
            &client_id,
            &token,
            json!({}),
            &[("host", "players.example:3000")],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["servers"], json!(["https://players.example:3000"]));

        let (status, forwarded) = register_http_with_headers(
            &app,
            &client_id,
            &token,
            json!({}),
            &[
                ("host", "players.example:3000"),
                ("x-forwarded-proto", "https"),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{forwarded}");
        assert_eq!(forwarded["servers"], json!(["https://players.example:3000"]));
    }

    #[tokio::test]
    async fn standalone_register_omits_servers_when_no_valid_url_is_known() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let _public = EnvRestore::set("SIGNAGE_PUBLIC_URL", Some("http://insecure.example"));
        let _tls = EnvRestore::set("SIGNAGE_TLS", Some("0"));

        let state = crate::test_db::runtime_state().await;
        let app = crate::api::router(state);
        let token = "m".repeat(32);
        let client_id = format!("servers-omit-{}", uuid::Uuid::new_v4().simple());

        let (status, body) = register_http(&app, &client_id, &token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            body.get("servers").is_none(),
            "invalid public URL and missing origin must omit servers: {body}"
        );

        let (status, lan_http) = register_http_with_headers(
            &app,
            &client_id,
            &token,
            json!({}),
            &[("host", "10.0.0.8:3000")],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{lan_http}");
        assert!(
            lan_http.get("servers").is_none(),
            "non-loopback HTTP origin must be omitted: {lan_http}"
        );
    }

    #[tokio::test]
    async fn cluster_hooks_can_replace_standalone_servers_list() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let _public = EnvRestore::set("SIGNAGE_PUBLIC_URL", Some("https://standalone.example"));

        let recorder = Arc::new(RecordingHooks {
            inject_servers: true,
            ..RecordingHooks::default()
        });
        let state = crate::test_db::runtime_state()
            .await
            .with_cluster_hooks(recorder);
        let app = crate::api::router(state);
        let token = "h".repeat(32);
        let client_id = format!("servers-hook-{}", uuid::Uuid::new_v4().simple());

        let (status, body) = register_http(&app, &client_id, &token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["servers"],
            json!(["https://primary.example", "https://standby.example"]),
            "hooks run after standalone servers are populated and may replace the list: {body}"
        );
    }

    async fn admin_session(repo: &crate::api::ClientRepository, username: &str) -> String {
        let auth = crate::auth::AuthState::from_env();
        let token = auth.issue_for(username, "admin");
        let now = chrono::Utc::now().to_rfc3339();
        crate::interactive_data::x(
            repo,
            "INSERT INTO users (id, username, display_name, role, password_hash, active, created_at, updated_at) VALUES (?1, ?2, ?2, 'admin', 'x', true, ?3, ?3)",
            &[
                crate::interactive_data::DVal::t(username),
                crate::interactive_data::DVal::t(username),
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

    async fn admin_http(
        app: &axum::Router,
        method: &str,
        uri: &str,
        token: &str,
        body: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"));
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let response = app
            .clone()
            .oneshot(req.body(Body::from(body.unwrap_or("").to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    #[tokio::test]
    async fn admin_can_set_clear_and_filter_client_site_tags() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        let admin = admin_session(&repo, "site-admin").await;
        let app = crate::api::router(state);
        let token_a = "a".repeat(32);
        let token_b = "b".repeat(32);
        let client_a = format!("site-a-{}", uuid::Uuid::new_v4().simple());
        let client_b = format!("site-b-{}", uuid::Uuid::new_v4().simple());
        let (status, _) = register_http(&app, &client_a, &token_a, json!({})).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = register_http(&app, &client_b, &token_b, json!({})).await;
        assert_eq!(status, StatusCode::OK);

        let (status, listed) = admin_http(&app, "GET", "/api/clients", &admin, None).await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        let listed = listed.as_array().expect("default list is an array");
        let untagged = listed.iter().find(|row| row["id"] == json!(client_a)).unwrap();
        assert!(untagged.get("site").is_some(), "{untagged}");
        assert!(untagged.get("building").is_some(), "{untagged}");
        assert_eq!(untagged["site"], Value::Null);
        assert_eq!(untagged["building"], Value::Null);

        let (status, saved) = admin_http(
            &app,
            "PATCH",
            &format!("/api/clients/{client_a}/site-tags"),
            &admin,
            Some(r#"{"site":"  HQ  ","building":"West"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["site"], json!("HQ"));
        assert_eq!(saved["building"], json!("West"));

        let (status, filtered) =
            admin_http(&app, "GET", "/api/clients?site=HQ", &admin, None).await;
        assert_eq!(status, StatusCode::OK, "{filtered}");
        let ids: Vec<_> = filtered
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_string())
            .collect();
        assert!(ids.contains(&client_a), "{ids:?}");
        assert!(!ids.contains(&client_b), "{ids:?}");

        let (status, both) = admin_http(
            &app,
            "GET",
            "/api/clients?site=HQ&building=West",
            &admin,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{both}");
        assert_eq!(both.as_array().unwrap().len(), 1);
        assert_eq!(both[0]["id"], json!(client_a));

        let (status, cleared) = admin_http(
            &app,
            "PATCH",
            &format!("/api/clients/{client_a}/site-tags"),
            &admin,
            Some(r#"{"site":"","building":null}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{cleared}");
        assert_eq!(cleared["site"], Value::Null);
        assert_eq!(cleared["building"], Value::Null);

        let events = repo.list_audit_events(20).await.unwrap();
        assert!(
            events.iter().any(|event| event.event_type == "client_site_tags"
                && event.target.as_deref() == Some(client_a.as_str())),
            "{events:?}"
        );

        let too_long = "x".repeat(65);
        let (status, _) = admin_http(
            &app,
            "PATCH",
            &format!("/api/clients/{client_a}/site-tags"),
            &admin,
            Some(&format!(r#"{{"site":"{too_long}"}}"#)),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn heartbeat_site_hint_fills_null_site_and_never_overwrites_admin_tag() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        let admin = admin_session(&repo, "hint-admin").await;
        let app = crate::api::router(state);
        let token = "h".repeat(32);
        let client_id = format!("site-hint-{}", uuid::Uuid::new_v4().simple());

        let (status, first) =
            register_http(&app, &client_id, &token, json!({"site": "  Campus  "})).await;
        assert_eq!(status, StatusCode::OK, "{first}");
        assert_eq!(first["site"], json!("Campus"));

        let (status, saved) = admin_http(
            &app,
            "PATCH",
            &format!("/api/clients/{client_id}/site-tags"),
            &admin,
            Some(r#"{"site":"HQ","building":"A"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");

        let (status, second) =
            register_http(&app, &client_id, &token, json!({"site": "Other"})).await;
        assert_eq!(status, StatusCode::OK, "{second}");
        assert_eq!(second["site"], json!("HQ"));
        assert_eq!(second["building"], json!("A"));

        let (status, omitted) = register_http(&app, &client_id, &token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{omitted}");
        assert_eq!(omitted["site"], json!("HQ"));
    }

    #[tokio::test]
    async fn cluster_hooks_see_client_site_and_building() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let recorder = Arc::new(RecordingHooks::default());
        let state = crate::test_db::runtime_state()
            .await
            .with_cluster_hooks(recorder.clone());
        let repo = state.client_repository();
        let admin = admin_session(&repo, "hook-admin").await;
        let app = crate::api::router(state);
        let token = "c".repeat(32);
        let client_id = format!("site-hook-{}", uuid::Uuid::new_v4().simple());
        let (status, _) = register_http(&app, &client_id, &token, json!({})).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = admin_http(
            &app,
            "PATCH",
            &format!("/api/clients/{client_id}/site-tags"),
            &admin,
            Some(r#"{"site":"HQ","building":"West"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = register_http(&app, &client_id, &token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let seen = recorder
            .checkins
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let last = seen.last().expect("check-in context");
        assert_eq!(last.client_id, client_id);
        assert_eq!(last.site.as_deref(), Some("HQ"));
        assert_eq!(last.building.as_deref(), Some("West"));
    }

    #[tokio::test]
    async fn read_only_maintenance_blocks_site_tag_writes() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        let _maint = crate::maintenance::TestGuard::activate();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        let admin = admin_session(&repo, "maint-site-admin").await;
        let app = crate::api::router(state);
        let token = "m".repeat(32);
        let client_id = format!("site-maint-{}", uuid::Uuid::new_v4().simple());
        let (status, _) = register_http(&app, &client_id, &token, json!({})).await;
        assert_eq!(status, StatusCode::OK);

        _maint.enable(Some("site tags"));
        let (status, body) = admin_http(
            &app,
            "PATCH",
            &format!("/api/clients/{client_id}/site-tags"),
            &admin,
            Some(r#"{"site":"HQ"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["error"], json!("maintenance_read_only"));

        let (status, listed) = admin_http(&app, "GET", "/api/clients", &admin, None).await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        let row = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == json!(client_id))
            .unwrap();
        assert_eq!(row["site"], Value::Null);
    }
}
