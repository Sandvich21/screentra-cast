//! Process-local heartbeat buffer, live status overlay, and client token-hash cache.
//!
//! Steady-state `POST /api/clients/register` calls update an in-memory map and
//! skip Postgres. Durable events (first registration, command results, display
//! list or metadata changes, token/enrollment changes) still write through.
//! A periodic bulk flush persists buffered `last_seen`, metrics, display rows,
//! and `client_heartbeats`. Status reads overlay the buffer so the dashboard
//! never shows a player as stale between flushes.

use crate::api::ClientRepository;
use crate::postgres::RegisteredClientTuple;
use crate::records::{ClientDisplayRecord, ClientDisplayRegistration, ClientRegistration};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;
use subtle::ConstantTimeEq;

pub const ENV_FLUSH_SECONDS: &str = "SIGNAGE_HEARTBEAT_FLUSH_SECONDS";
pub const DEFAULT_FLUSH_SECONDS: u64 = 30;
pub const MIN_FLUSH_SECONDS: u64 = 30;
pub const MAX_FLUSH_SECONDS: u64 = 60;

static STORE: OnceLock<RwLock<Option<Arc<crate::postgres::PostgresStore>>>> = OnceLock::new();
static STATE: OnceLock<Mutex<BufferState>> = OnceLock::new();
static TOKEN_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static TOKEN_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
pub(crate) static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Debug)]
pub struct CachedClientAuth {
    pub exists: bool,
    pub enrolled: bool,
    pub token_hash: Option<String>,
    pub snapshot: Option<DurableSnapshot>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DurableSnapshot {
    pub name: String,
    pub address: String,
    pub role: String,
    pub version: Option<String>,
    pub theme: Option<String>,
    pub touch_binding: Option<String>,
    pub installer_detected_max_displays: Option<i64>,
    pub max_displays: Option<i64>,
    pub last_command_result: Option<String>,
    pub last_command_at: Option<String>,
    pub token_hash: Option<String>,
    pub enrolled: bool,
    pub displays: Vec<DisplayIdentity>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayIdentity {
    pub display_index: i64,
    pub connector: Option<String>,
    pub label: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub refresh_rate: Option<f32>,
    pub enabled: Option<bool>,
    pub last_error: Option<String>,
    pub display_key: Option<String>,
    pub gpu: Option<String>,
    pub gpu_driver: Option<String>,
    pub drm_device: Option<String>,
}

#[derive(Clone, Debug)]
struct BufferedHeartbeat {
    client: ClientRegistration,
    displays: Vec<ClientDisplayRegistration>,
    dirty: bool,
}

#[derive(Default)]
struct BufferState {
    heartbeats: HashMap<String, BufferedHeartbeat>,
    auth: HashMap<String, CachedClientAuth>,
}

fn store_slot() -> &'static RwLock<Option<Arc<crate::postgres::PostgresStore>>> {
    STORE.get_or_init(|| RwLock::new(None))
}

fn state() -> &'static Mutex<BufferState> {
    STATE.get_or_init(|| Mutex::new(BufferState::default()))
}

fn lock_state() -> std::sync::MutexGuard<'static, BufferState> {
    state().lock().unwrap_or_else(|error| error.into_inner())
}

/// Remember the process Postgres store so shutdown, backup, and the flush loop
/// can persist buffered heartbeats without threading the repository through
/// every hook.
pub fn init(store: Arc<crate::postgres::PostgresStore>) {
    *store_slot()
        .write()
        .unwrap_or_else(|error| error.into_inner()) = Some(store);
}

fn current_store() -> Option<Arc<crate::postgres::PostgresStore>> {
    store_slot()
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

pub fn flush_interval() -> Duration {
    Duration::from_secs(flush_interval_seconds())
}

pub fn flush_interval_seconds() -> u64 {
    std::env::var(ENV_FLUSH_SECONDS)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_FLUSH_SECONDS)
        .clamp(MIN_FLUSH_SECONDS, MAX_FLUSH_SECONDS)
}

pub fn hash_client_auth_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    format!("{:x}", hasher.finalize())
}

pub fn token_matches(expected_hash: &str, supplied: &str) -> bool {
    hash_client_auth_token(supplied)
        .as_bytes()
        .ct_eq(expected_hash.as_bytes())
        .unwrap_u8()
        == 1
}

fn display_identity(display: &ClientDisplayRegistration) -> DisplayIdentity {
    DisplayIdentity {
        display_index: display.display_index,
        connector: display.connector.clone(),
        label: display.label.clone(),
        width: display.width,
        height: display.height,
        refresh_rate: display.refresh_rate,
        enabled: display.enabled,
        last_error: display.last_error.clone(),
        display_key: display.display_key.clone(),
        gpu: display.gpu.clone(),
        gpu_driver: display.gpu_driver.clone(),
        drm_device: display.drm_device.clone(),
    }
}

fn display_identity_from_record(display: &ClientDisplayRecord) -> DisplayIdentity {
    DisplayIdentity {
        display_index: display.display_index,
        connector: display.connector.clone(),
        label: display.label.clone(),
        width: display.width,
        height: display.height,
        refresh_rate: display.refresh_rate,
        enabled: Some(display.enabled),
        last_error: display.last_error.clone(),
        display_key: display.display_key.clone(),
        gpu: display.gpu.clone(),
        gpu_driver: display.gpu_driver.clone(),
        drm_device: display.drm_device.clone(),
    }
}

fn snapshot_from_row(
    row: &RegisteredClientTuple,
    token_hash: Option<String>,
    displays: Vec<DisplayIdentity>,
) -> DurableSnapshot {
    DurableSnapshot {
        name: row.1.clone(),
        address: row.2.clone(),
        role: row.3.clone(),
        version: row.4.clone(),
        theme: row.20.clone(),
        touch_binding: row.19.clone(),
        installer_detected_max_displays: row.18,
        max_displays: row.17,
        last_command_result: row.15.clone(),
        last_command_at: row.16.clone(),
        token_hash,
        enrolled: row.14 != 0,
        displays,
    }
}

fn snapshot_from_heartbeat(
    client: &ClientRegistration,
    displays: &[ClientDisplayRegistration],
    enrolled: bool,
) -> DurableSnapshot {
    DurableSnapshot {
        name: client.name.clone(),
        address: client.address.clone(),
        role: client.role.clone(),
        version: client.version.clone(),
        theme: client.theme.clone(),
        touch_binding: client.touch_binding.clone(),
        installer_detected_max_displays: client.installer_detected_max_displays,
        max_displays: client.max_displays,
        last_command_result: client.last_command_result.clone(),
        last_command_at: client.last_command_at.clone(),
        token_hash: client.client_auth_token_hash.clone(),
        enrolled,
        displays: displays.iter().map(display_identity).collect(),
    }
}

/// Load the per-client auth record, using the in-memory cache when present.
pub async fn lookup_client_auth(
    repository: &ClientRepository,
    client_id: &str,
) -> Result<CachedClientAuth, String> {
    if let Some(cached) = lock_state().auth.get(client_id).cloned() {
        TOKEN_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        return Ok(cached);
    }
    TOKEN_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
    let row = repository.get_registered_client_from_db(client_id).await?;
    let token_hash = repository
        .get_client_auth_token_hash_from_db(client_id)
        .await?;
    let cached = if let Some(row) = row {
        let displays = repository
            .list_client_displays_from_db(client_id)
            .await?
            .2
            .iter()
            .map(display_identity_from_record)
            .collect();
        CachedClientAuth {
            exists: true,
            enrolled: row.14 != 0,
            token_hash: token_hash.clone(),
            snapshot: Some(snapshot_from_row(&row, token_hash, displays)),
        }
    } else {
        return Ok(CachedClientAuth {
            exists: false,
            enrolled: false,
            token_hash: None,
            snapshot: None,
        });
    };
    lock_state()
        .auth
        .insert(client_id.to_string(), cached.clone());
    Ok(cached)
}

pub fn invalidate_auth(client_id: &str) {
    lock_state().auth.remove(client_id);
}

/// Drop every cached token hash. Used after a LISTEN reconnect so a missed
/// credential notification cannot leave a stale hash in memory.
pub fn invalidate_all_auth() {
    lock_state().auth.clear();
}

pub async fn cached_token_hash(
    repository: &ClientRepository,
    client_id: &str,
) -> Result<Option<String>, String> {
    Ok(lookup_client_auth(repository, client_id).await?.token_hash)
}

/// True when the heartbeat must be written through immediately.
pub fn requires_write_through(
    auth: &CachedClientAuth,
    client: &ClientRegistration,
    displays: &[ClientDisplayRegistration],
    command_result_present: bool,
) -> bool {
    if !auth.exists {
        return true;
    }
    if command_result_present {
        return true;
    }
    let Some(snapshot) = auth.snapshot.as_ref() else {
        return true;
    };
    if client.last_command_result.is_some()
        && client.last_command_result != snapshot.last_command_result
    {
        return true;
    }
    if client
        .client_auth_token_hash
        .as_ref()
        .is_some_and(|hash| snapshot.token_hash.as_ref() != Some(hash))
    {
        return true;
    }
    if snapshot.token_hash.is_none() && client.client_auth_token_hash.is_some() {
        return true;
    }
    if client.name != snapshot.name
        || client.address != snapshot.address
        || client.role != snapshot.role
        || client.version != snapshot.version
        || client.theme != snapshot.theme
        || client.touch_binding != snapshot.touch_binding
        || client.installer_detected_max_displays != snapshot.installer_detected_max_displays
        || (client.max_displays.is_some() && client.max_displays != snapshot.max_displays)
    {
        return true;
    }
    let incoming: Vec<DisplayIdentity> = displays.iter().map(display_identity).collect();
    incoming != snapshot.displays
}

pub fn record_heartbeat(
    client: &ClientRegistration,
    displays: &[ClientDisplayRegistration],
    persisted: bool,
) {
    let mut guard = lock_state();
    guard.heartbeats.insert(
        client.id.clone(),
        BufferedHeartbeat {
            client: client.clone(),
            displays: displays.to_vec(),
            dirty: !persisted,
        },
    );
}

pub fn remember_auth_after_write(
    client: &ClientRegistration,
    displays: &[ClientDisplayRegistration],
    enrolled: bool,
) {
    let mut guard = lock_state();
    let previous_hash = guard
        .auth
        .get(&client.id)
        .and_then(|cached| cached.token_hash.clone());
    let token_hash = client.client_auth_token_hash.clone().or(previous_hash);
    let mut snapshot = snapshot_from_heartbeat(client, displays, enrolled);
    snapshot.token_hash = token_hash.clone();
    guard.auth.insert(
        client.id.clone(),
        CachedClientAuth {
            exists: true,
            enrolled,
            token_hash,
            snapshot: Some(snapshot),
        },
    );
}

pub fn invalidate_client(client_id: &str) {
    let mut guard = lock_state();
    guard.heartbeats.remove(client_id);
    guard.auth.remove(client_id);
}

pub fn overlay_registered_row(row: &mut RegisteredClientTuple) {
    let guard = lock_state();
    let Some(entry) = guard.heartbeats.get(&row.0) else {
        return;
    };
    let client = &entry.client;
    row.1 = client.name.clone();
    row.2 = client.address.clone();
    row.3 = client.role.clone();
    row.4 = client.version.clone();
    row.5 = client.uptime_seconds;
    row.6 = client.cpu_usage.map(|value| value as f32);
    row.7 = client.memory_used;
    row.8 = client.memory_total;
    row.9 = client.disk_used;
    row.10 = client.disk_total;
    row.11 = client.active_layout_id.clone();
    row.13 = client.last_seen.clone();
    if client.last_command_result.is_some() {
        row.15 = client.last_command_result.clone();
        row.16 = client.last_command_at.clone();
    }
    if client.theme.is_some() {
        row.20 = client.theme.clone();
    }
}

pub fn overlay_registered_rows(rows: &mut [RegisteredClientTuple]) {
    for row in rows {
        overlay_registered_row(row);
    }
}

pub fn overlay_display_last_seen(client_id: &str, displays: &mut [ClientDisplayRecord]) {
    let guard = lock_state();
    let Some(entry) = guard.heartbeats.get(client_id) else {
        return;
    };
    for display in displays {
        display.last_seen = entry.client.last_seen.clone();
        if let Some(buffered) = entry
            .displays
            .iter()
            .find(|item| item.display_index == display.display_index)
        {
            if buffered.last_error.is_some() {
                display.last_error = buffered.last_error.clone();
            }
        }
    }
}

pub fn overlay_display_last_seen_value(client_id: &str, last_seen: &mut String) {
    if let Some(entry) = lock_state().heartbeats.get(client_id) {
        *last_seen = entry.client.last_seen.clone();
    }
}

#[cfg(test)]
pub fn pending_flush_count() -> usize {
    lock_state()
        .heartbeats
        .values()
        .filter(|entry| entry.dirty)
        .count()
}

fn dirty_entries() -> Vec<(ClientRegistration, Vec<ClientDisplayRegistration>)> {
    lock_state()
        .heartbeats
        .values()
        .filter(|entry| entry.dirty)
        .map(|entry| (entry.client.clone(), entry.displays.clone()))
        .collect()
}

fn mark_flushed(entries: &[(ClientRegistration, Vec<ClientDisplayRegistration>)]) {
    let mut guard = lock_state();
    for (client, _) in entries {
        if let Some(current) = guard.heartbeats.get_mut(&client.id) {
            if current.client.last_seen == client.last_seen {
                current.dirty = false;
            }
        }
    }
}

/// Persist dirty buffered heartbeats. Background ticks pass `respect_read_only`
/// so maintenance can keep entries in memory; backup and shutdown flush anyway.
pub async fn flush_dirty(
    store: &crate::postgres::PostgresStore,
    respect_read_only: bool,
) -> Result<usize, String> {
    if respect_read_only && crate::maintenance::writes_paused() {
        return Ok(0);
    }
    let entries = dirty_entries();
    if entries.is_empty() {
        return Ok(0);
    }
    store.flush_buffered_heartbeats(&entries).await?;
    mark_flushed(&entries);
    Ok(entries.len())
}

pub async fn flush_all(store: &crate::postgres::PostgresStore) -> Result<usize, String> {
    flush_dirty(store, false).await
}

pub async fn flush_before_backup(store: &crate::postgres::PostgresStore) -> Result<usize, String> {
    flush_all(store).await
}

pub async fn flush_on_shutdown() -> Result<usize, String> {
    let Some(store) = current_store() else {
        return Ok(0);
    };
    flush_all(&store).await
}

pub async fn background_flush_tick() -> Result<usize, String> {
    let Some(store) = current_store() else {
        return Ok(0);
    };
    flush_dirty(&store, true).await
}

pub fn spawn_flush_loop() {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(flush_interval());
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if let Err(error) = background_flush_tick().await {
                log::warn!("heartbeat flush failed: {error}");
            }
        }
    });
}

/// Authenticate a client token for rate-limit keying. Unauthenticated callers
/// stay on the source-IP bucket.
pub async fn authenticated_client_id(
    repository: &ClientRepository,
    client_id: &str,
    token: &str,
) -> bool {
    if !(32..=256).contains(&token.len()) || !token.is_ascii() {
        return false;
    }
    match cached_token_hash(repository, client_id).await {
        Ok(Some(expected)) => token_matches(&expected, token),
        _ => false,
    }
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    *lock_state() = BufferState::default();
    TOKEN_CACHE_HITS.store(0, Ordering::Relaxed);
    TOKEN_CACHE_MISSES.store(0, Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn token_cache_hits() -> u64 {
    TOKEN_CACHE_HITS.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn token_cache_misses() -> u64 {
    TOKEN_CACHE_MISSES.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn cached_auth_present(client_id: &str) -> bool {
    lock_state().auth.contains_key(client_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::records::{ClientDisplayRegistration, ClientRegistration};
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::http::{Request, StatusCode};
    use chrono::{Duration as ChronoDuration, Utc};
    use std::net::SocketAddr;
    use tower::ServiceExt;

    fn sample_client(id: &str, last_seen: &str, cpu: f64) -> ClientRegistration {
        ClientRegistration {
            id: id.into(),
            name: format!("Player {id}"),
            address: "10.0.0.8".into(),
            role: "player".into(),
            version: Some("0.1.22".into()),
            uptime_seconds: Some(12),
            cpu_usage: Some(cpu),
            cpu_temp: Some(41.0),
            memory_used: Some(100),
            memory_total: Some(200),
            disk_used: Some(30),
            disk_total: Some(40),
            active_layout_id: Some("layout-a".into()),
            last_seen: last_seen.into(),
            last_command_result: None,
            last_command_at: None,
            installer_detected_max_displays: Some(1),
            touch_binding: None,
            theme: Some("dark".into()),
            max_displays: Some(1),
            client_auth_token_hash: Some(hash_client_auth_token(&"t".repeat(32))),
        }
    }

    fn sample_display(index: i64) -> ClientDisplayRegistration {
        ClientDisplayRegistration {
            display_index: index,
            connector: Some("HDMI-A-1".into()),
            label: Some("Main".into()),
            width: Some(1920),
            height: Some(1080),
            refresh_rate: Some(60.0),
            enabled: Some(true),
            last_error: None,
            display_key: None,
            gpu: None,
            gpu_driver: None,
            drm_device: None,
        }
    }

    async fn db_last_seen(store: &crate::postgres::PostgresStore, id: &str) -> Option<String> {
        store
            .client_for_tests()
            .await
            .query_opt("SELECT last_seen FROM clients WHERE id=$1", &[&id])
            .await
            .unwrap()
            .map(|row| row.get(0))
    }

    async fn db_cpu(store: &crate::postgres::PostgresStore, id: &str) -> Option<f64> {
        store
            .client_for_tests()
            .await
            .query_opt("SELECT cpu_usage FROM clients WHERE id=$1", &[&id])
            .await
            .unwrap()
            .and_then(|row| row.get(0))
    }

    async fn heartbeat_count(store: &crate::postgres::PostgresStore, id: &str) -> i64 {
        store
            .client_for_tests()
            .await
            .query_one(
                "SELECT count(*) FROM client_heartbeats WHERE client_id=$1",
                &[&id],
            )
            .await
            .unwrap()
            .get(0)
    }

    async fn register_http(
        repository: &ClientRepository,
        client_id: &str,
        token: &str,
        extra: serde_json::Value,
    ) -> crate::api::ConnectedClientInfo {
        let mut payload = serde_json::json!({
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
        let parsed: crate::api::ClientRegisterRequest =
            serde_json::from_value(payload).expect("register payload");
        let state = crate::api::RuntimeState::postgres(repository.postgres_store());
        let value = crate::api::register_client(
            axum::extract::State(state),
            axum::http::HeaderMap::new(),
            axum::http::Uri::from_static("/api/clients/register"),
            axum::Json(parsed),
        )
            .await
            .expect("register")
            .0;
        serde_json::from_value(value).expect("register response")
    }

    #[test]
    fn flush_interval_clamps_to_thirty_through_sixty_seconds() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let previous = std::env::var_os(ENV_FLUSH_SECONDS);
        unsafe {
            std::env::remove_var(ENV_FLUSH_SECONDS);
        }
        assert_eq!(flush_interval_seconds(), 30);
        unsafe {
            std::env::set_var(ENV_FLUSH_SECONDS, "10");
        }
        assert_eq!(flush_interval_seconds(), 30);
        unsafe {
            std::env::set_var(ENV_FLUSH_SECONDS, "45");
        }
        assert_eq!(flush_interval_seconds(), 45);
        unsafe {
            std::env::set_var(ENV_FLUSH_SECONDS, "90");
        }
        assert_eq!(flush_interval_seconds(), 60);
        unsafe {
            match previous {
                Some(value) => std::env::set_var(ENV_FLUSH_SECONDS, value),
                None => std::env::remove_var(ENV_FLUSH_SECONDS),
            }
        }
    }

    #[tokio::test]
    async fn steady_state_heartbeat_stays_in_memory_and_overlays_status_reads() {
        let _lock = TEST_LOCK.lock().await;
        reset_for_test();
        let repository = crate::test_db::repo().await;
        let store = repository.postgres_store();
        let token = "a".repeat(32);
        let client_id = format!("hb-steady-{}", uuid::Uuid::new_v4().simple());

        let first = register_http(&repository, &client_id, &token, serde_json::json!({})).await;
        let persisted_seen = db_last_seen(&store, &client_id).await.expect("first write");
        let persisted_cpu = db_cpu(&store, &client_id).await;
        let persisted_heartbeats = heartbeat_count(&store, &client_id).await;
        assert_eq!(persisted_heartbeats, 1);

        tokio::time::sleep(Duration::from_millis(20)).await;
        let second = register_http(
            &repository,
            &client_id,
            &token,
            serde_json::json!({"cpu_usage": 44.0, "uptime_seconds": 80}),
        )
        .await;
        assert_ne!(second.last_seen, first.last_seen);
        assert_eq!(
            db_last_seen(&store, &client_id).await.as_deref(),
            Some(persisted_seen.as_str()),
            "steady-state heartbeat must not write last_seen immediately"
        );
        assert_eq!(db_cpu(&store, &client_id).await, persisted_cpu);
        assert_eq!(
            heartbeat_count(&store, &client_id).await,
            persisted_heartbeats
        );
        assert_eq!(pending_flush_count(), 1);

        let listed = crate::api::connected_clients(
            axum::extract::State(repository.clone()),
            None,
            axum::extract::Query(crate::api::ClientListQuery::default()),
        )
        .await
        .expect("dashboard list");
        let overlay = listed
            .0
            .iter()
            .find(|row| row.id == client_id)
            .expect("dashboard list");
        assert_eq!(overlay.last_seen, second.last_seen);
        assert_eq!(overlay.status, "online");
        assert_eq!(overlay.cpu_usage, Some(44.0));

        let stale_before = repository.count_stale_clients(300).await.unwrap();
        store
            .client_for_tests()
            .await
            .execute(
                "UPDATE clients SET last_seen=$1 WHERE id=$2",
                &[
                    &(Utc::now() - ChronoDuration::seconds(400)).to_rfc3339(),
                    &client_id,
                ],
            )
            .await
            .unwrap();
        let stale_after_db = store.count_stale_clients(300).await.unwrap();
        assert!(stale_after_db >= 1, "raw DB count should see the aged row");
        let stale_overlay = repository.count_stale_clients(300).await.unwrap();
        assert_eq!(
            stale_overlay, stale_before,
            "overlay must keep a freshly heartbeating client out of the stale count"
        );

        let displays = repository.list_client_displays(&client_id).await.unwrap();
        assert_eq!(displays.2[0].last_seen, second.last_seen);
        let seen = chrono::DateTime::parse_from_rfc3339(&displays.2[0].last_seen)
            .expect("display last_seen");
        assert!(
            Utc::now()
                .signed_duration_since(seen.with_timezone(&Utc))
                .num_seconds()
                <= crate::checkin::online_threshold_secs(),
            "display status overlay must keep the player online"
        );
    }

    #[tokio::test]
    async fn write_through_on_new_client_command_result_display_and_token_changes() {
        let _lock = TEST_LOCK.lock().await;
        reset_for_test();
        let repository = crate::test_db::repo().await;
        let store = repository.postgres_store();
        let token = "b".repeat(32);
        let client_id = format!("hb-sync-{}", uuid::Uuid::new_v4().simple());

        register_http(&repository, &client_id, &token, serde_json::json!({})).await;
        assert!(db_last_seen(&store, &client_id).await.is_some());
        assert_eq!(
            pending_flush_count(),
            0,
            "first registration writes through"
        );

        register_http(
            &repository,
            &client_id,
            &token,
            serde_json::json!({
                "last_command_result": {"action": "reload_layout", "ok": true},
                "last_command_at": Utc::now().to_rfc3339()
            }),
        )
        .await;
        let command: Option<String> = store
            .client_for_tests()
            .await
            .query_one(
                "SELECT last_command_result FROM clients WHERE id=$1",
                &[&client_id],
            )
            .await
            .unwrap()
            .get(0);
        assert!(
            command
                .as_deref()
                .is_some_and(|value| value.contains("reload_layout")),
            "command result must persist immediately, got {command:?}"
        );

        register_http(
            &repository,
            &client_id,
            &token,
            serde_json::json!({
                "displays": [
                    {"display_index": 0, "connector": "HDMI-A-1", "width": 1920, "height": 1080, "enabled": true},
                    {"display_index": 1, "connector": "HDMI-A-2", "width": 1280, "height": 720, "enabled": true}
                ]
            }),
        )
        .await;
        let display_count: i64 = store
            .client_for_tests()
            .await
            .query_one(
                "SELECT count(*) FROM client_displays WHERE client_id=$1",
                &[&client_id],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(display_count, 2, "display list change must write through");

        let before_meta = db_last_seen(&store, &client_id).await.unwrap();
        register_http(
            &repository,
            &client_id,
            &token,
            serde_json::json!({"hostname": "Renamed Lobby", "version": "0.1.23"}),
        )
        .await;
        let name: String = store
            .client_for_tests()
            .await
            .query_one("SELECT name FROM clients WHERE id=$1", &[&client_id])
            .await
            .unwrap()
            .get(0);
        assert_eq!(name, "Renamed Lobby");
        assert_ne!(db_last_seen(&store, &client_id).await.unwrap(), before_meta);

        repository.set_client_enrolled(&client_id).await.unwrap();
        assert!(
            !cached_auth_present(&client_id),
            "enrollment must invalidate the token-hash cache"
        );
        let auth = lookup_client_auth(&repository, &client_id).await.unwrap();
        assert!(auth.enrolled);

        let new_token = "c".repeat(32);
        let new_hash = hash_client_auth_token(&new_token);
        store
            .client_for_tests()
            .await
            .execute(
                "UPDATE clients SET client_auth_token_hash=$1 WHERE id=$2",
                &[&new_hash, &client_id],
            )
            .await
            .unwrap();
        invalidate_client(&client_id);
        let rotated = lookup_client_auth(&repository, &client_id).await.unwrap();
        assert_eq!(rotated.token_hash.as_deref(), Some(new_hash.as_str()));
        register_http(&repository, &client_id, &new_token, serde_json::json!({})).await;
        assert_eq!(db_last_seen(&store, &client_id).await.is_some(), true);
    }

    #[tokio::test]
    async fn bulk_flush_persists_metrics_and_heartbeats_then_clears_dirty_entries() {
        let _lock = TEST_LOCK.lock().await;
        reset_for_test();
        let repository = crate::test_db::repo().await;
        let store = repository.postgres_store();
        init(store.clone());
        let token = "d".repeat(32);
        let first_id = format!("hb-flush-a-{}", uuid::Uuid::new_v4().simple());
        let second_id = format!("hb-flush-b-{}", uuid::Uuid::new_v4().simple());

        register_http(&repository, &first_id, &token, serde_json::json!({})).await;
        register_http(&repository, &second_id, &token, serde_json::json!({})).await;
        let first_seen = db_last_seen(&store, &first_id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let buffered = register_http(
            &repository,
            &first_id,
            &token,
            serde_json::json!({"cpu_usage": 77.0, "uptime_seconds": 99}),
        )
        .await;
        register_http(
            &repository,
            &second_id,
            &token,
            serde_json::json!({"cpu_usage": 12.0}),
        )
        .await;
        assert_eq!(pending_flush_count(), 2);
        assert_eq!(
            db_last_seen(&store, &first_id).await.as_deref(),
            Some(first_seen.as_str())
        );

        let flushed = flush_all(&store).await.expect("bulk flush");
        assert_eq!(flushed, 2);
        assert_eq!(pending_flush_count(), 0);
        assert_eq!(
            db_last_seen(&store, &first_id).await.as_deref(),
            Some(buffered.last_seen.as_str())
        );
        assert_eq!(db_cpu(&store, &first_id).await, Some(77.0));
        assert_eq!(heartbeat_count(&store, &first_id).await, 2);
        assert_eq!(heartbeat_count(&store, &second_id).await, 2);
        assert_eq!(flush_all(&store).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn backup_and_shutdown_flush_and_read_only_pauses_background_flush() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        let maint = crate::maintenance::TestGuard::activate();
        let _lock = TEST_LOCK.lock().await;
        reset_for_test();
        let repository = crate::test_db::repo().await;
        let store = repository.postgres_store();
        init(store.clone());
        let token = "e".repeat(32);
        let client_id = format!("hb-pause-{}", uuid::Uuid::new_v4().simple());

        register_http(&repository, &client_id, &token, serde_json::json!({})).await;
        let persisted = db_last_seen(&store, &client_id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let buffered = register_http(
            &repository,
            &client_id,
            &token,
            serde_json::json!({"cpu_usage": 19.0}),
        )
        .await;
        assert_eq!(pending_flush_count(), 1);

        maint.enable(Some("heartbeat flush pause"));
        assert_eq!(background_flush_tick().await.unwrap(), 0);
        assert_eq!(
            pending_flush_count(),
            1,
            "read-only must keep buffered entries"
        );
        assert_eq!(
            db_last_seen(&store, &client_id).await.as_deref(),
            Some(persisted.as_str())
        );
        maint.disable();

        assert_eq!(flush_before_backup(&store).await.unwrap(), 1);
        assert_eq!(
            db_last_seen(&store, &client_id).await.as_deref(),
            Some(buffered.last_seen.as_str())
        );
        assert_eq!(pending_flush_count(), 0);

        tokio::time::sleep(Duration::from_millis(20)).await;
        let after_backup = register_http(
            &repository,
            &client_id,
            &token,
            serde_json::json!({"cpu_usage": 21.0}),
        )
        .await;
        assert_eq!(pending_flush_count(), 1);
        assert_eq!(flush_on_shutdown().await.unwrap(), 1);
        assert_eq!(
            db_last_seen(&store, &client_id).await.as_deref(),
            Some(after_backup.last_seen.as_str())
        );
        assert_eq!(pending_flush_count(), 0);
    }

    #[tokio::test]
    async fn token_hash_cache_hits_and_invalidates_on_rotation_and_delete() {
        let _lock = TEST_LOCK.lock().await;
        reset_for_test();
        let repository = crate::test_db::repo().await;
        let store = repository.postgres_store();
        let token = "f".repeat(32);
        let client_id = format!("hb-cache-{}", uuid::Uuid::new_v4().simple());

        register_http(&repository, &client_id, &token, serde_json::json!({})).await;
        let misses_after_register = token_cache_misses();
        assert!(cached_auth_present(&client_id));

        let first = lookup_client_auth(&repository, &client_id).await.unwrap();
        let second = lookup_client_auth(&repository, &client_id).await.unwrap();
        assert_eq!(first.token_hash, second.token_hash);
        assert!(token_cache_hits() >= 2);
        assert_eq!(token_cache_misses(), misses_after_register);

        register_http(&repository, &client_id, &token, serde_json::json!({})).await;
        assert!(
            token_cache_hits() >= 3,
            "steady-state register should reuse the cached token hash"
        );

        let rotated = hash_client_auth_token(&"g".repeat(32));
        store
            .client_for_tests()
            .await
            .execute(
                "UPDATE clients SET client_auth_token_hash=$1 WHERE id=$2",
                &[&rotated, &client_id],
            )
            .await
            .unwrap();
        invalidate_client(&client_id);
        assert!(!cached_auth_present(&client_id));
        let after_rotate = lookup_client_auth(&repository, &client_id).await.unwrap();
        assert_eq!(after_rotate.token_hash.as_deref(), Some(rotated.as_str()));

        repository.delete_client(&client_id).await.unwrap();
        assert!(!cached_auth_present(&client_id));
        let missing = lookup_client_auth(&repository, &client_id).await.unwrap();
        assert!(!missing.exists);
        assert!(missing.token_hash.is_none());
        assert!(
            !cached_auth_present(&client_id),
            "missing clients must not stick in the token-hash cache"
        );
    }

    #[tokio::test]
    async fn clients_rate_limit_keys_authenticated_client_id_across_shared_source_ip() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _lock = TEST_LOCK.lock().await;
        reset_for_test();
        let previous = std::env::var_os("SIGNAGE_ALLOW_DEFAULT_PASSWORD");
        unsafe {
            std::env::set_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD", "1");
        }
        let state = crate::test_db::runtime_state().await;
        let repository = state.client_repository();
        let token_a = "h".repeat(32);
        let token_b = "i".repeat(32);
        let client_a = format!("hb-rl-a-{}", uuid::Uuid::new_v4().simple());
        let client_b = format!("hb-rl-b-{}", uuid::Uuid::new_v4().simple());
        register_http(&repository, &client_a, &token_a, serde_json::json!({})).await;
        register_http(&repository, &client_b, &token_b, serde_json::json!({})).await;

        let app = crate::api::router(state);
        let peer: SocketAddr = "203.0.113.40:40111".parse().unwrap();

        let request_for = |client_id: &str, token: &str| {
            let mut request = Request::builder()
                .method("GET")
                .uri(format!("/api/clients/{client_id}/config"))
                .header("X-SCREENTRA-CLIENT-TOKEN", token)
                .body(Body::empty())
                .unwrap();
            request.extensions_mut().insert(ConnectInfo(peer));
            request
        };

        for _ in 0..crate::rate_limit::POLICY_REGISTER.max_requests {
            let response = app
                .clone()
                .oneshot(request_for(&client_a, &token_a))
                .await
                .unwrap();
            assert_ne!(
                response.status(),
                StatusCode::TOO_MANY_REQUESTS,
                "client A should stay under its own 120/min budget"
            );
        }
        let limited = app
            .clone()
            .oneshot(request_for(&client_a, &token_a))
            .await
            .unwrap();
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);

        let other = app
            .clone()
            .oneshot(request_for(&client_b, &token_b))
            .await
            .unwrap();
        assert_ne!(
            other.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "client B sharing the same NAT address must have its own bucket"
        );

        let mut unauth = Request::builder()
            .method("GET")
            .uri(format!("/api/clients/{client_b}/config"))
            .body(Body::empty())
            .unwrap();
        unauth.extensions_mut().insert(ConnectInfo(peer));
        let unauth_response = app.oneshot(unauth).await.unwrap();
        assert_ne!(unauth_response.status(), StatusCode::TOO_MANY_REQUESTS);
        unsafe {
            match previous {
                Some(value) => std::env::set_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD", value),
                None => std::env::remove_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD"),
            }
        }
    }

    #[test]
    fn write_through_detects_metadata_display_and_token_changes() {
        reset_for_test();
        let token = hash_client_auth_token(&"t".repeat(32));
        let client = sample_client("unit-client", "2026-12-26T00:00:00Z", 1.0);
        let displays = vec![sample_display(0)];
        let auth = CachedClientAuth {
            exists: true,
            enrolled: true,
            token_hash: Some(token.clone()),
            snapshot: Some(snapshot_from_heartbeat(&client, &displays, true)),
        };
        assert!(!requires_write_through(&auth, &client, &displays, false));
        assert!(requires_write_through(&auth, &client, &displays, true));

        let mut renamed = client.clone();
        renamed.name = "Other".into();
        assert!(requires_write_through(&auth, &renamed, &displays, false));

        let mut extra = displays.clone();
        extra.push(sample_display(1));
        assert!(requires_write_through(&auth, &client, &extra, false));

        let mut rotated = client.clone();
        rotated.client_auth_token_hash = Some(hash_client_auth_token(&"z".repeat(32)));
        assert!(requires_write_through(&auth, &rotated, &displays, false));

        let missing = CachedClientAuth {
            exists: false,
            enrolled: false,
            token_hash: None,
            snapshot: None,
        };
        assert!(requires_write_through(&missing, &client, &displays, false));
    }
}
