//! Postgres `LISTEN`/`NOTIFY` for cache invalidation and display overrides.
//!
//! `LISTEN` needs a session that stays open, so this module keeps one dedicated
//! `tokio-postgres` connection outside the deadpool pool (same TLS setup as
//! [`crate::advisory_lock`]). Write paths still invalidate the local
//! [`crate::response_cache::ResponseCache`] immediately, then emit a best-effort
//! `NOTIFY`. Other nodes sharing the database apply the same invalidation when
//! the notification arrives. A dropped listener reconnects with capped backoff
//! and clears the local cache once so notifications missed while disconnected
//! cannot leave stale entries behind.
//!
//! `NOTIFY` failures are logged and never fail an already-committed request.

use serde::{Deserialize, Serialize};
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tokio_postgres::{AsyncMessage, Client};

/// Channel used for `ResponseCache` and token-hash invalidation.
pub const CHANNEL_INVALIDATE: &str = "screentra_invalidate";
/// Channel used when display overrides are set, updated, or cleared.
pub const CHANNEL_OVERRIDE: &str = "screentra_override";

const LISTEN_INVALIDATE_SQL: &str = "LISTEN screentra_invalidate";
const LISTEN_OVERRIDE_SQL: &str = "LISTEN screentra_override";
const NOTIFY_SQL: &str = "SELECT pg_notify($1, $2)";
const LISTEN_APPLICATION_NAME: &str = "screentra-cast-listen";
const INITIAL_BACKOFF: Duration = Duration::from_millis(200);
const MAX_BACKOFF: Duration = Duration::from_secs(8);
const OVERRIDE_BROADCAST_CAPACITY: usize = 64;

static PROCESS_DATABASE_URL: OnceLock<String> = OnceLock::new();
static OVERRIDE_BUS: OnceLock<broadcast::Sender<OverrideEvent>> = OnceLock::new();

/// Scope carried on `screentra_invalidate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvalidateScope {
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl InvalidateScope {
    pub fn all() -> Self {
        Self {
            scope: "all".to_string(),
            id: None,
        }
    }

    pub fn client(id: impl Into<String>) -> Self {
        Self {
            scope: "client".to_string(),
            id: Some(id.into()),
        }
    }

    pub fn layout(id: impl Into<String>) -> Self {
        Self {
            scope: "layout".to_string(),
            id: Some(id.into()),
        }
    }

    pub fn addon(id: impl Into<String>) -> Self {
        Self {
            scope: "addon".to_string(),
            id: Some(id.into()),
        }
    }

    pub fn token(id: impl Into<String>) -> Self {
        Self {
            scope: "token".to_string(),
            id: Some(id.into()),
        }
    }

    fn to_payload(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| r#"{"scope":"all"}"#.to_string())
    }
}

/// Event carried on `screentra_override` and delivered to in-process subscribers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverrideEvent {
    pub display: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

impl OverrideEvent {
    pub fn set(display: impl Into<String>, width: u32, height: u32) -> Self {
        Self {
            display: display.into(),
            action: "set".to_string(),
            width: Some(width),
            height: Some(height),
        }
    }

    pub fn clear(display: impl Into<String>) -> Self {
        Self {
            display: display.into(),
            action: "clear".to_string(),
            width: None,
            height: None,
        }
    }

    fn to_payload(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(
                r#"{{"display":{},"action":{}}}"#,
                serde_json::to_string(&self.display).unwrap_or_else(|_| "\"\"".to_string()),
                serde_json::to_string(&self.action).unwrap_or_else(|_| "\"set\"".to_string())
            )
        })
    }
}

/// Remember the process database URL so mutation helpers can emit `NOTIFY`.
pub fn remember_database_url(url: &str) {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return;
    }
    let _ = PROCESS_DATABASE_URL.set(trimmed.to_string());
}

fn process_database_url() -> Option<String> {
    PROCESS_DATABASE_URL
        .get()
        .cloned()
        .or_else(|| crate::postgres::configured_database_url().ok())
}

fn override_bus() -> &'static broadcast::Sender<OverrideEvent> {
    OVERRIDE_BUS.get_or_init(|| broadcast::channel(OVERRIDE_BROADCAST_CAPACITY).0)
}

/// Subscribe to display-override events. Phase 4 emergency overrides and a
/// cluster add-on can wait on this receiver for immediate in-process delivery.
pub fn subscribe_overrides() -> broadcast::Receiver<OverrideEvent> {
    override_bus().subscribe()
}

fn broadcast_override(event: OverrideEvent) {
    let _ = override_bus().send(event);
}

/// Start the dedicated listener. It runs until [`crate::shutdown::requested`].
pub fn spawn(url: &str) {
    remember_database_url(url);
    let url = url.to_string();
    tokio::spawn(async move {
        run_until(url, crate::shutdown::requested()).await;
    });
}

/// Run the listener until `shutdown` resolves. Used by tests with a private
/// shutdown signal so they do not depend on the process-wide flag.
pub async fn run_until(url: String, shutdown: impl Future<Output = ()>) {
    tokio::pin!(shutdown);
    let mut backoff = INITIAL_BACKOFF;
    let mut listened_once = false;
    loop {
        match listen_session(&url, shutdown.as_mut()).await {
            ListenEnd::Shutdown => {
                log::info!("Postgres LISTEN task stopped");
                return;
            }
            ListenEnd::Disconnected { listened } => {
                if listened || listened_once {
                    log::warn!(
                        "Postgres LISTEN connection dropped; invalidating local caches before reconnect"
                    );
                    invalidate_local_after_disconnect();
                    listened_once = true;
                    backoff = INITIAL_BACKOFF;
                } else {
                    log::warn!("Postgres LISTEN connection failed; retrying");
                }
                tokio::select! {
                    _ = shutdown.as_mut() => {
                        log::info!("Postgres LISTEN task stopped");
                        return;
                    }
                    _ = tokio::time::sleep(backoff) => {}
                }
                if !listened {
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                }
            }
        }
    }
}

enum ListenEnd {
    Shutdown,
    Disconnected { listened: bool },
}

fn invalidate_local_after_disconnect() {
    crate::response_cache::invalidate_all();
    crate::heartbeat_buffer::invalidate_all_auth();
}

async fn open_dedicated(url: &str) -> Result<(Client, JoinHandle<()>), String> {
    let (mut config, connector, _) = crate::db_tls::config_and_connector(url)?;
    config.application_name(LISTEN_APPLICATION_NAME);
    let (client, connection) = config
        .connect(connector)
        .await
        .map_err(|error| format!("PostgreSQL LISTEN connection failed: {error}"))?;
    let handle = tokio::spawn(async move {
        let _ = connection.await;
    });
    Ok((client, handle))
}

async fn close_connection(handle: Option<JoinHandle<()>>) {
    if let Some(handle) = handle {
        handle.abort();
        let _ = handle.await;
    }
}

async fn listen_session(
    url: &str,
    mut shutdown: std::pin::Pin<&mut impl Future<Output = ()>>,
) -> ListenEnd {
    let (mut config, connector, _) = match crate::db_tls::config_and_connector(url) {
        Ok(parts) => parts,
        Err(error) => {
            log::warn!("Postgres LISTEN setup failed: {error}");
            return ListenEnd::Disconnected { listened: false };
        }
    };
    config.application_name(LISTEN_APPLICATION_NAME);
    let (client, mut connection) = match config.connect(connector).await {
        Ok(pair) => pair,
        Err(error) => {
            log::warn!("PostgreSQL LISTEN connection failed: {error}");
            return ListenEnd::Disconnected { listened: false };
        }
    };

    let (notify_tx, mut notify_rx) = tokio::sync::mpsc::unbounded_channel();
    let connection_task = tokio::spawn(async move {
        loop {
            let message = poll_fn(|cx| Pin::new(&mut connection).poll_message(cx)).await;
            match message {
                Some(Ok(AsyncMessage::Notification(notification))) => {
                    if notify_tx.send(notification).is_err() {
                        break;
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(error)) => {
                    log::warn!("Postgres LISTEN connection error: {error}");
                    break;
                }
                None => break,
            }
        }
    });

    if let Err(error) = client.batch_execute(LISTEN_INVALIDATE_SQL).await {
        log::warn!("LISTEN {CHANNEL_INVALIDATE} failed: {error}");
        drop(client);
        close_connection(Some(connection_task)).await;
        return ListenEnd::Disconnected { listened: false };
    }
    if let Err(error) = client.batch_execute(LISTEN_OVERRIDE_SQL).await {
        log::warn!("LISTEN {CHANNEL_OVERRIDE} failed: {error}");
        drop(client);
        close_connection(Some(connection_task)).await;
        return ListenEnd::Disconnected { listened: false };
    }
    log::info!("Listening on {CHANNEL_INVALIDATE} and {CHANNEL_OVERRIDE}");

    let end = loop {
        tokio::select! {
            _ = shutdown.as_mut() => break ListenEnd::Shutdown,
            notification = notify_rx.recv() => {
                match notification {
                    Some(notification) => {
                        handle_notification(notification.channel(), notification.payload());
                    }
                    None => break ListenEnd::Disconnected { listened: true },
                }
            }
        }
    };
    drop(client);
    close_connection(Some(connection_task)).await;
    end
}

fn handle_notification(channel: &str, payload: &str) {
    match channel {
        CHANNEL_INVALIDATE => apply_invalidate_payload(payload),
        CHANNEL_OVERRIDE => apply_override_payload(payload),
        other => log::debug!("ignoring Postgres notification on {other}"),
    }
}

/// Apply a `screentra_invalidate` payload to local caches. Unknown or empty
/// payloads clear everything so a malformed message cannot leave stale data.
pub fn apply_invalidate_payload(payload: &str) {
    let scope = parse_invalidate_payload(payload);
    match (scope.scope.as_str(), scope.id.as_deref()) {
        ("client", Some(id)) if !id.is_empty() => {
            crate::response_cache::invalidate_client(id);
        }
        ("layout", Some(id)) if !id.is_empty() => {
            crate::response_cache::invalidate_layout(id);
        }
        ("addon", Some(id)) if !id.is_empty() => {
            crate::response_cache::invalidate_addon(id);
        }
        ("token", Some(id)) if !id.is_empty() => {
            crate::heartbeat_buffer::invalidate_auth(id);
        }
        _ => {
            crate::response_cache::invalidate_all();
            crate::heartbeat_buffer::invalidate_all_auth();
        }
    }
}

fn parse_invalidate_payload(payload: &str) -> InvalidateScope {
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return InvalidateScope::all();
    }
    serde_json::from_str(trimmed).unwrap_or_else(|_| InvalidateScope::all())
}

/// Apply a `screentra_override` payload: drop cached config/player responses
/// and broadcast to in-process subscribers.
pub fn apply_override_payload(payload: &str) {
    crate::response_cache::invalidate_all();
    let event = parse_override_payload(payload);
    broadcast_override(event);
}

fn parse_override_payload(payload: &str) -> OverrideEvent {
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return OverrideEvent {
            display: String::new(),
            action: "set".to_string(),
            width: None,
            height: None,
        };
    }
    serde_json::from_str(trimmed).unwrap_or_else(|_| OverrideEvent {
        display: trimmed.to_string(),
        action: "set".to_string(),
        width: None,
        height: None,
    })
}

async fn notify_with_url(url: &str, channel: &str, payload: &str) -> Result<(), String> {
    let (client, connection) = open_dedicated(url).await?;
    let result = client
        .query_one(NOTIFY_SQL, &[&channel, &payload])
        .await
        .map(|_| ())
        .map_err(|error| format!("PostgreSQL pg_notify({channel}) failed: {error}"));
    drop(client);
    close_connection(Some(connection)).await;
    result
}

async fn notify_channel(channel: &str, payload: &str) {
    let Some(url) = process_database_url() else {
        return;
    };
    if let Err(error) = notify_with_url(&url, channel, payload).await {
        log::warn!("Postgres NOTIFY {channel} failed (request already committed): {error}");
    }
}

/// Emit `screentra_invalidate`. Failures are logged and ignored.
pub async fn notify_invalidate(scope: &InvalidateScope) {
    notify_channel(CHANNEL_INVALIDATE, &scope.to_payload()).await;
}

/// Emit `screentra_override`. Failures are logged and ignored.
pub async fn notify_override(event: &OverrideEvent) {
    notify_channel(CHANNEL_OVERRIDE, &event.to_payload()).await;
}

/// Invalidate every cached response locally, then notify other nodes.
pub async fn invalidate_all() {
    crate::response_cache::invalidate_all();
    notify_invalidate(&InvalidateScope::all()).await;
}

/// Invalidate one client's cached responses locally, then notify other nodes.
pub async fn invalidate_client(client_id: &str) {
    crate::response_cache::invalidate_client(client_id);
    notify_invalidate(&InvalidateScope::client(client_id)).await;
}

/// Invalidate one layout's cached player responses locally, then notify.
pub async fn invalidate_layout(layout_id: &str) {
    crate::response_cache::invalidate_layout(layout_id);
    notify_invalidate(&InvalidateScope::layout(layout_id)).await;
}

/// Invalidate one add-on's cached channel responses locally, then notify.
pub async fn invalidate_addon(addon_id: &str) {
    crate::response_cache::invalidate_addon(addon_id);
    notify_invalidate(&InvalidateScope::addon(addon_id)).await;
}

/// Drop one client's token-hash cache locally, then notify other nodes.
pub async fn invalidate_token(client_id: &str) {
    crate::heartbeat_buffer::invalidate_auth(client_id);
    notify_invalidate(&InvalidateScope::token(client_id)).await;
}

/// Drop one client's heartbeat and token-hash cache locally, then notify.
pub async fn invalidate_client_auth(client_id: &str) {
    crate::heartbeat_buffer::invalidate_client(client_id);
    crate::response_cache::invalidate_client(client_id);
    notify_invalidate(&InvalidateScope::token(client_id)).await;
    notify_invalidate(&InvalidateScope::client(client_id)).await;
}

/// Record a display override locally (cache + subscribers) and notify.
pub async fn publish_override(event: OverrideEvent) {
    crate::response_cache::invalidate_all();
    broadcast_override(event.clone());
    notify_override(&event).await;
}

/// Test helper: emit `NOTIFY` on `url` without using the process URL.
#[cfg(test)]
pub async fn notify_invalidate_on(url: &str, scope: &InvalidateScope) -> Result<(), String> {
    notify_with_url(url, CHANNEL_INVALIDATE, &scope.to_payload()).await
}

/// Test helper: emit an override `NOTIFY` on `url`.
#[cfg(test)]
pub async fn notify_override_on(url: &str, event: &OverrideEvent) -> Result<(), String> {
    notify_with_url(url, CHANNEL_OVERRIDE, &event.to_payload()).await
}

/// Handle returned by [`start_for_test`].
#[cfg(test)]
pub struct TestListener {
    shutdown: watch::Sender<bool>,
    join: JoinHandle<()>,
}

#[cfg(test)]
impl TestListener {
    pub async fn stop(self) {
        let _ = self.shutdown.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(5), self.join).await;
    }
}

/// Start a listener bound to `url` with a private shutdown signal.
#[cfg(test)]
pub fn start_for_test(url: &str) -> TestListener {
    let (shutdown, mut rx) = watch::channel(false);
    let url = url.to_string();
    let join = tokio::spawn(async move {
        run_until(url, async move {
            let _ = rx.wait_for(|stopping| *stopping).await;
        })
        .await;
    });
    TestListener { shutdown, join }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::response_cache::{self, CacheKey};
    use std::time::Instant;

    fn cache_guard() -> std::sync::MutexGuard<'static, ()> {
        response_cache::TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn store_client(client_id: &str) {
        response_cache::store_canonical(
            CacheKey::DisplayConfig {
                client_id: client_id.to_string(),
                display_index: 0,
            },
            br#"{"assigned_layout_id":"layout-a"}"#.to_vec(),
            Some(client_id.to_string()),
            Some("layout-a".into()),
            None,
        );
        response_cache::store_canonical(
            CacheKey::ClientConfig {
                client_id: client_id.to_string(),
            },
            br#"{"client_id":"x"}"#.to_vec(),
            Some(client_id.to_string()),
            None,
            None,
        );
    }

    fn store_layout(layout_id: &str) {
        response_cache::store_canonical(
            CacheKey::LayoutPlayer {
                layout_id: layout_id.to_string(),
            },
            br#"{"id":"layout-a"}"#.to_vec(),
            None,
            Some(layout_id.to_string()),
            None,
        );
    }

    fn client_cached(client_id: &str) -> bool {
        response_cache::lookup(&CacheKey::ClientConfig {
            client_id: client_id.to_string(),
        })
        .is_some()
    }

    fn layout_cached(layout_id: &str) -> bool {
        response_cache::lookup(&CacheKey::LayoutPlayer {
            layout_id: layout_id.to_string(),
        })
        .is_some()
    }

    async fn wait_until(mut predicate: impl FnMut() -> bool, label: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if predicate() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for {label}");
    }

    async fn wait_until_listening(url: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if listening_backends(url).await > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for LISTEN session");
    }

    async fn listening_backends(url: &str) -> i64 {
        let (config, connector, _) = crate::db_tls::config_and_connector(url).expect("tls config");
        let (client, connection) = config.connect(connector).await.expect("connect");
        let handle = tokio::spawn(connection);
        let row = client
            .query_one(
                "SELECT COUNT(*) FROM pg_stat_activity WHERE application_name = $1 AND datname = current_database()",
                &[&LISTEN_APPLICATION_NAME],
            )
            .await
            .expect("count listen backends");
        let count: i64 = row.get(0);
        drop(client);
        handle.abort();
        let _ = handle.await;
        count
    }

    #[test]
    fn invalidate_payload_round_trip_and_unknown_falls_back_to_all() {
        let scoped = InvalidateScope::client("client-a");
        let parsed: InvalidateScope = serde_json::from_str(&scoped.to_payload()).unwrap();
        assert_eq!(parsed, scoped);
        assert_eq!(parse_invalidate_payload(""), InvalidateScope::all());
        assert_eq!(parse_invalidate_payload("not-json"), InvalidateScope::all());
        let override_event = OverrideEvent::set("HDMI-A-1", 1920, 1080);
        let parsed: OverrideEvent = serde_json::from_str(&override_event.to_payload()).unwrap();
        assert_eq!(parsed, override_event);
    }

    #[test]
    fn apply_invalidate_payload_honors_scope() {
        let _guard = cache_guard();
        response_cache::reset_for_test();
        response_cache::set_ttl_for_test(Duration::from_secs(60));
        store_client("client-a");
        store_client("client-b");
        store_layout("layout-a");
        apply_invalidate_payload(&InvalidateScope::client("client-a").to_payload());
        assert!(!client_cached("client-a"));
        assert!(client_cached("client-b"));
        assert!(layout_cached("layout-a"));
        apply_invalidate_payload(&InvalidateScope::layout("layout-a").to_payload());
        assert!(!layout_cached("layout-a"));
        apply_invalidate_payload(&InvalidateScope::all().to_payload());
        assert!(!client_cached("client-b"));
        response_cache::reset_for_test();
    }

    #[tokio::test]
    async fn notify_invalidate_reaches_listener_and_clears_scoped_and_full_cache() {
        let _guard = cache_guard();
        response_cache::reset_for_test();
        response_cache::set_ttl_for_test(Duration::from_secs(60));
        let url = crate::test_db::fresh_url().await;
        let listener = start_for_test(&url);
        wait_until_listening(&url).await;

        store_client("client-a");
        store_client("client-b");
        store_layout("layout-a");
        notify_invalidate_on(&url, &InvalidateScope::client("client-a"))
            .await
            .expect("notify client scope");
        wait_until(|| !client_cached("client-a"), "scoped client invalidation").await;
        assert!(
            client_cached("client-b"),
            "scoped notify must leave other clients cached"
        );
        assert!(layout_cached("layout-a"));

        notify_invalidate_on(&url, &InvalidateScope::layout("layout-a"))
            .await
            .expect("notify layout scope");
        wait_until(|| !layout_cached("layout-a"), "scoped layout invalidation").await;
        assert!(client_cached("client-b"));

        notify_invalidate_on(&url, &InvalidateScope::all())
            .await
            .expect("notify full invalidation");
        wait_until(
            || !client_cached("client-b") && response_cache::len_for_test() == 0,
            "full cache invalidation",
        )
        .await;

        listener.stop().await;
        response_cache::reset_for_test();
    }

    #[tokio::test]
    async fn notify_override_invalidates_cache_and_reaches_subscribers() {
        let _guard = cache_guard();
        response_cache::reset_for_test();
        response_cache::set_ttl_for_test(Duration::from_secs(60));
        let url = crate::test_db::fresh_url().await;
        let listener = start_for_test(&url);
        wait_until_listening(&url).await;

        store_client("client-override");
        store_layout("layout-override");
        let mut subscriber = subscribe_overrides();
        let event = OverrideEvent::set("HDMI-A-1", 1366, 768);
        notify_override_on(&url, &event)
            .await
            .expect("notify override");

        wait_until(
            || !client_cached("client-override") && !layout_cached("layout-override"),
            "override cache invalidation",
        )
        .await;

        let received = tokio::time::timeout(Duration::from_secs(5), subscriber.recv())
            .await
            .expect("subscriber wait")
            .expect("subscriber event");
        assert_eq!(received, event);

        let cleared = OverrideEvent::clear("HDMI-A-1");
        notify_override_on(&url, &cleared)
            .await
            .expect("notify override clear");
        let received_clear = tokio::time::timeout(Duration::from_secs(5), subscriber.recv())
            .await
            .expect("subscriber clear wait")
            .expect("subscriber clear event");
        assert_eq!(received_clear, cleared);

        listener.stop().await;
        response_cache::reset_for_test();
    }

    #[tokio::test]
    async fn listener_shuts_down_cleanly_without_hanging() {
        let url = crate::test_db::fresh_url().await;
        let listener = start_for_test(&url);
        wait_until_listening(&url).await;
        let stopped = tokio::time::timeout(Duration::from_secs(5), listener.stop()).await;
        assert!(stopped.is_ok(), "listener shutdown must not hang");
        wait_until_not_listening(&url).await;
    }

    async fn wait_until_not_listening(url: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if listening_backends(url).await == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("LISTEN session still open after shutdown");
    }

    #[tokio::test]
    async fn notify_failure_is_non_fatal() {
        notify_with_url(
            "host=127.0.0.1 port=1 user=nobody dbname=none connect_timeout=1",
            CHANNEL_INVALIDATE,
            &InvalidateScope::all().to_payload(),
        )
        .await
        .expect_err("notify against a closed port must fail");
        notify_invalidate(&InvalidateScope::all()).await;
        notify_override(&OverrideEvent::clear("HDMI-A-1")).await;
    }

    #[tokio::test]
    async fn reconnect_after_drop_invalidates_local_cache() {
        let _guard = cache_guard();
        response_cache::reset_for_test();
        response_cache::set_ttl_for_test(Duration::from_secs(60));
        let url = crate::test_db::fresh_url().await;
        let listener = start_for_test(&url);
        wait_until_listening(&url).await;
        store_client("client-reconnect");
        terminate_listen_backends(&url).await;
        wait_until(
            || !client_cached("client-reconnect"),
            "cache clear after LISTEN reconnect",
        )
        .await;
        wait_until_listening(&url).await;
        listener.stop().await;
        response_cache::reset_for_test();
    }

    async fn terminate_listen_backends(url: &str) {
        let (config, connector, _) = crate::db_tls::config_and_connector(url).expect("tls config");
        let (client, connection) = config.connect(connector).await.expect("connect");
        let handle = tokio::spawn(connection);
        client
            .execute(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE application_name = $1 AND datname = current_database() AND pid <> pg_backend_pid()",
                &[&LISTEN_APPLICATION_NAME],
            )
            .await
            .expect("terminate listen backend");
        drop(client);
        handle.abort();
        let _ = handle.await;
    }
}
