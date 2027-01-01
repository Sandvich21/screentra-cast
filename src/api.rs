use crate::backup_api;
use crate::addons::{AddonError, AddonManifest, AddonRecord, AddonWidgetRegistration, ClientAddonStatusReport};
use crate::records::{ClientDisplayRegistration, ClientRegistration};
use crate::display::detect_displays;
use crate::models::{
    CreateLayoutSet, CreateLayoutSetItem, DisplayAssignment, DisplayInfo, DisplayMode, DisplayState,
    Layout, LayoutFolder, LayoutSetEntry, LayoutSetSummary, LayoutSetWithItems, SystemStatus, TemplateMeta,
    UpdateLayoutSet, WidgetPreset, WidgetPresetAsset, WidgetPresetMeta, WidgetType,
};
use crate::schedule::ScheduleEntry;
use crate::system::get_system_status;
use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Extension, FromRef, Multipart, Path, Query, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Json as AxumJson, Response},
    routing::{get, post, patch, delete, put},
    Json, Router,
};
use chrono::Utc;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path as StdPath, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;
use tower::ServiceExt;
use uuid::Uuid;




fn internal_server_error() -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".to_string())
}

#[derive(Clone)]
pub(crate) enum ClientRepository {
    Postgres(Arc<crate::postgres::PostgresStore>),
}

#[derive(Clone)]
pub(crate) enum AddonStorageRepository {
    Postgres(Arc<crate::postgres::PostgresStore>),
}

impl AddonStorageRepository {
    async fn set(
        &self,
        addon_id: &str,
        storage_key: &str,
        value_json: &str,
        updated_at: &str,
    ) -> Result<(), String> {
        match self {
            Self::Postgres(store) => store
                .set_addon_storage(addon_id, storage_key, value_json, updated_at)
                .await,
        }
    }

    async fn get(&self, addon_id: &str, storage_key: &str) -> Result<Option<String>, String> {
        match self {
            Self::Postgres(store) => store.get_addon_storage(addon_id, storage_key).await,
        }
    }

    async fn delete(&self, addon_id: &str, storage_key: &str) -> Result<bool, String> {
        match self {
            Self::Postgres(store) => store.delete_addon_storage(addon_id, storage_key).await,
        }
    }

    async fn delete_namespace(&self, addon_id: &str) -> Result<u64, String> {
        match self {
            Self::Postgres(store) => store.delete_addon_storage_namespace(addon_id).await,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RepositoryBackend {
    Postgres,
}

/// PostgreSQL is the only backend. `SIGNAGE_REPOSITORY_BACKEND` may be left unset or set to
/// `postgres`; the SQLite backend was removed after 0.1.13, so `sqlite` is refused with a pointer
/// to the migration tool instead of silently starting on an empty database.
pub(crate) fn repository_backend_from_value(
    value: Option<&str>,
) -> Result<RepositoryBackend, String> {
    match value.map(str::trim) {
        None | Some("") | Some("postgres") => Ok(RepositoryBackend::Postgres),
        Some("sqlite") => Err(
            "SIGNAGE_REPOSITORY_BACKEND=sqlite is no longer supported: Screentra Cast runs on PostgreSQL only. \
             Migrate the SQLite database with tools/migrate_sqlite_to_postgres.py, then set \
             SIGNAGE_REPOSITORY_BACKEND=postgres and SIGNAGE_DATABASE_URL."
                .to_string(),
        ),
        Some(value) => Err(format!(
            "SIGNAGE_REPOSITORY_BACKEND must be 'postgres' (or unset); got '{value}'"
        )),
    }
}

pub(crate) fn configured_repository_backend() -> Result<RepositoryBackend, String> {
    let value = std::env::var("SIGNAGE_REPOSITORY_BACKEND").ok();
    repository_backend_from_value(value.as_deref())
}

#[derive(Clone)]
pub struct RuntimeState {
    client_repository: ClientRepository,
    addon_storage_repository: AddonStorageRepository,
    auth_repository: crate::auth::AuthRepository,
    backup_repository: backup_api::BackupMetadataRepository,
    pub(crate) metrics: crate::observability::Metrics,
    cluster_hooks: std::sync::Arc<dyn crate::cluster_hooks::ClusterHooks>,
    discovered_clients: std::sync::Arc<crate::discovery::DiscoveredClients>,
    adoption: crate::adoption::SharedAdoptionRuntime,
}

impl RuntimeState {
    pub async fn from_env() -> Result<Self, String> {
        configured_repository_backend()?;
        crate::postgres::apply_initial_schema().await?;
        let store = Arc::new(crate::postgres::PostgresStore::connect().await?);
        let state = Self::postgres(store);
        crate::emergency_page::ensure_default(&state.client_repository())
            .await
            .map_err(|error| format!("emergency page setting: {error}"))?;
        Ok(state)
    }

    /// Every repository on one PostgreSQL store.
    pub(crate) fn postgres(store: Arc<crate::postgres::PostgresStore>) -> Self {
        Self {
            client_repository: ClientRepository::Postgres(store.clone()),
            addon_storage_repository: AddonStorageRepository::Postgres(store.clone()),
            auth_repository: crate::auth::AuthRepository::Postgres(store.clone()),
            backup_repository: backup_api::BackupMetadataRepository::Postgres(store),
            metrics: crate::observability::Metrics::new(),
            cluster_hooks: crate::cluster_hooks::cluster_hooks(),
            discovered_clients: std::sync::Arc::new(crate::discovery::DiscoveredClients::new()),
            adoption: std::sync::Arc::new(crate::adoption::AdoptionRuntime::new()),
        }
    }

    pub(crate) fn cluster_hooks(&self) -> std::sync::Arc<dyn crate::cluster_hooks::ClusterHooks> {
        self.cluster_hooks.clone()
    }

    /// Override hooks for one test process without mutating the global OnceLock.
    #[cfg(test)]
    pub(crate) fn with_cluster_hooks(
        mut self,
        hooks: std::sync::Arc<dyn crate::cluster_hooks::ClusterHooks>,
    ) -> Self {
        self.cluster_hooks = hooks;
        self
    }

    pub(crate) fn client_repository(&self) -> ClientRepository {
        self.client_repository.clone()
    }

    pub(crate) fn auth_repository(&self) -> crate::auth::AuthRepository {
        self.auth_repository.clone()
    }

    pub(crate) fn postgres_store(&self) -> Arc<crate::postgres::PostgresStore> {
        match &self.client_repository {
            ClientRepository::Postgres(store) => store.clone(),
        }
    }

    pub(crate) fn discovered_clients(&self) -> std::sync::Arc<crate::discovery::DiscoveredClients> {
        self.discovered_clients.clone()
    }

    pub(crate) fn adoption(&self) -> crate::adoption::SharedAdoptionRuntime {
        self.adoption.clone()
    }

    pub fn configure_adoption(&self, config: crate::adoption::AdoptionServerConfig) {
        self.adoption.configure(config);
    }
}

impl FromRef<RuntimeState> for ClientRepository {
    fn from_ref(state: &RuntimeState) -> Self {
        state.client_repository.clone()
    }
}

impl FromRef<RuntimeState> for AddonStorageRepository {
    fn from_ref(state: &RuntimeState) -> Self {
        state.addon_storage_repository.clone()
    }
}

impl FromRef<RuntimeState> for backup_api::BackupMetadataRepository {
    fn from_ref(state: &RuntimeState) -> Self {
        state.backup_repository.clone()
    }
}

impl FromRef<RuntimeState> for std::sync::Arc<dyn crate::cluster_hooks::ClusterHooks> {
    fn from_ref(state: &RuntimeState) -> Self {
        state.cluster_hooks.clone()
    }
}

type RegisteredClientRow = crate::postgres::RegisteredClientTuple;

impl ClientRepository {
    pub(crate) fn postgres_store(&self) -> Arc<crate::postgres::PostgresStore> {
        match self {
            Self::Postgres(store) => store.clone(),
        }
    }

    /// Database URL for dedicated sessions such as scheduled-job advisory locks.
    pub(crate) fn database_url(&self) -> &str {
        match self {
            Self::Postgres(store) => store.database_url(),
        }
    }

    pub(crate) async fn list_registered_clients_from_db(&self) -> Result<Vec<RegisteredClientRow>, String> {
        match self {
            Self::Postgres(db) => db.list_registered_clients().await,
        }
    }

    async fn list_registered_clients(&self) -> Result<Vec<RegisteredClientRow>, String> {
        let mut rows = self.list_registered_clients_from_db().await?;
        crate::heartbeat_buffer::overlay_registered_rows(&mut rows);
        Ok(rows)
    }

    pub(crate) async fn get_registered_client_from_db(
        &self,
        id: &str,
    ) -> Result<Option<RegisteredClientRow>, String> {
        match self {
            Self::Postgres(db) => db.get_registered_client(id).await,
        }
    }

    async fn get_registered_client(&self, id: &str) -> Result<Option<RegisteredClientRow>, String> {
        let mut row = self.get_registered_client_from_db(id).await?;
        if let Some(row) = row.as_mut() {
            crate::heartbeat_buffer::overlay_registered_row(row);
        }
        Ok(row)
    }

    async fn register_client(
        &self,
        client: &ClientRegistration,
        displays: &[ClientDisplayRegistration],
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.register_client(client, displays).await,
        }?;
        crate::pg_notify::invalidate_token(&client.id).await;
        Ok(())
    }

    pub(crate) async fn get_client_auth_token_hash_from_db(
        &self,
        client_id: &str,
    ) -> Result<Option<String>, String> {
        match self {
            Self::Postgres(db) => db.get_client_auth_token_hash(client_id).await,
        }
    }

    async fn get_client_auth_token_hash(&self, client_id: &str) -> Result<Option<String>, String> {
        crate::heartbeat_buffer::cached_token_hash(self, client_id).await
    }

    pub(crate) async fn get_display_assignment_and_last_seen(
        &self,
        client_id: &str,
        display_index: i64,
    ) -> Result<Option<(Option<String>, String)>, String> {
        let mut row = match self {
            Self::Postgres(db) => db
                .get_display_assignment_and_last_seen(client_id, display_index)
                .await
                .map(Some),
        }?;
        if let Some((_, last_seen)) = row.as_mut() {
            crate::heartbeat_buffer::overlay_display_last_seen_value(client_id, last_seen);
        }
        Ok(row)
    }

    async fn get_display_state(&self) -> Result<DisplayState, String> {
        match self {
            Self::Postgres(db) => db.get_display_state().await,
        }
    }

    pub(crate) async fn get_active_schedules_full(
        &self,
        current_time: &str,
        day_of_week: i32,
    ) -> Result<Vec<ScheduleEntry>, String> {
        match self {
            Self::Postgres(db) => db.get_active_schedules_full(current_time, day_of_week).await,
        }
    }

    pub(crate) async fn get_schedule_runtime_active(&self, id: &str) -> Result<Option<bool>, String> {
        match self {
            Self::Postgres(db) => db.get_schedule_runtime_active(id).await,
        }
    }

    pub(crate) async fn set_schedule_runtime_active(&self, id: &str, active: bool) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.set_schedule_runtime_active(id, active).await,
        }
    }

    pub(crate) async fn get_display_assignment(&self, display: &str) -> Result<Option<DisplayAssignment>, String> {
        match self {
            Self::Postgres(db) => db.get_display_assignment(display).await,
        }
    }

    pub(crate) async fn set_display_assignment(&self, display: &str, layout_id: Option<&str>) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.set_display_assignment(display, layout_id).await,
        }
    }

    async fn delete_display_assignment(&self, display: &str) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.delete_display_assignment(display).await,
        }
    }
    async fn get_display_overrides(&self) -> Result<std::collections::HashMap<String, (u32, u32)>, String> {
        match self {
            Self::Postgres(db) => db.get_display_overrides().await,
        }
    }

    async fn set_display_override(&self, display: &str, width: u32, height: u32) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.set_display_override(display, width, height).await,
        }
    }

    async fn clear_display_override(&self, display: &str) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.clear_display_override(display).await,
        }
    }

    pub(crate) async fn count_stale_clients(&self, threshold_secs: i64) -> Result<i64, String> {
        let rows = self.list_registered_clients().await?;
        let threshold = chrono::Duration::seconds(threshold_secs.max(0));
        let cutoff = Utc::now() - threshold;
        let mut stale = 0i64;
        for row in rows {
            if row.21 != 0 {
                continue;
            }
            let last_seen = row.13.trim();
            if last_seen.is_empty() {
                continue;
            }
            if let Ok(seen) = chrono::DateTime::parse_from_rfc3339(last_seen) {
                if seen.with_timezone(&Utc) < cutoff {
                    stale += 1;
                }
            }
        }
        Ok(stale)
    }
    pub(crate) async fn set_client_enrolled(&self, client_id: &str) -> Result<bool, String> {
        let changed = match self {
            Self::Postgres(db) => db.set_client_enrolled(client_id).await,
        }?;
        if changed {
            crate::heartbeat_buffer::invalidate_client(client_id);
            crate::pg_notify::notify_invalidate(&crate::pg_notify::InvalidateScope::token(client_id))
                .await;
        }
        Ok(changed)
    }

    async fn get_client_virtual_flag(&self, client_id: &str) -> Result<Option<bool>, String> {
        match self {
            Self::Postgres(db) => db.get_client_virtual_flag(client_id).await,
        }
    }

    pub(crate) async fn get_client_assignment(&self, client_id: &str) -> Result<Option<String>, String> {
        match self {
            Self::Postgres(db) => db.get_client_assignment(client_id).await,
        }
    }

    async fn set_client_assignment(&self, client_id: &str, layout_id: Option<&str>) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.set_client_assignment(client_id, layout_id).await,
        }
    }

    async fn bulk_set_display_layout(&self, client_id: &str, layout_id: Option<&str>) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.bulk_set_display_layout(client_id, layout_id).await,
        }
    }

    async fn bulk_set_client_assignment(
        &self,
        client_ids: &[String],
        layout_id: Option<&str>,
    ) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.bulk_set_client_assignment(client_ids, layout_id).await,
        }
    }

    async fn get_client_theme(&self, client_id: &str) -> Result<Option<String>, String> {
        match self {
            Self::Postgres(db) => db.get_client_theme(client_id).await,
        }
    }

    async fn set_client_theme(&self, client_id: &str, theme: &str) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.set_client_theme(client_id, theme).await,
        }
    }

    pub(crate) async fn get_client_site_tags(
        &self,
        client_id: &str,
    ) -> Result<Option<(Option<String>, Option<String>)>, String> {
        match self {
            Self::Postgres(db) => db.get_client_site_tags(client_id).await,
        }
    }

    pub(crate) async fn set_client_site_tags(
        &self,
        client_id: &str,
        site: Option<&str>,
        building: Option<&str>,
    ) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.set_client_site_tags(client_id, site, building).await,
        }
    }

    pub(crate) async fn apply_client_site_hint(
        &self,
        client_id: &str,
        site: &str,
    ) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.apply_client_site_hint(client_id, site).await,
        }
    }

    pub(crate) async fn get_client_update_ring(
        &self,
        client_id: &str,
    ) -> Result<Option<String>, String> {
        match self {
            Self::Postgres(db) => db.get_client_update_ring(client_id).await,
        }
    }

    pub(crate) async fn set_client_update_ring(
        &self,
        client_id: &str,
        ring: &str,
    ) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.set_client_update_ring(client_id, ring).await,
        }
    }

    pub(crate) async fn list_client_update_rings(&self) -> Result<Vec<(String, String)>, String> {
        match self {
            Self::Postgres(db) => db.list_client_update_rings().await,
        }
    }

    pub(crate) async fn list_client_update_targets(
        &self,
    ) -> Result<Vec<crate::postgres::ClientUpdateTargetRow>, String> {
        match self {
            Self::Postgres(db) => db.list_client_update_targets().await,
        }
    }

    pub(crate) async fn list_client_last_update_results(
        &self,
    ) -> Result<Vec<(String, Option<String>)>, String> {
        match self {
            Self::Postgres(db) => db.list_client_last_update_results().await,
        }
    }

    pub(crate) async fn list_client_prefetch_status(
        &self,
    ) -> Result<Vec<(String, Option<String>)>, String> {
        match self {
            Self::Postgres(db) => db.list_client_prefetch_status().await,
        }
    }

    pub(crate) async fn persist_client_prefetch_status(
        &self,
        client_id: &str,
        status_json: &str,
        reported_at: &str,
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => {
                db.persist_client_prefetch_status(client_id, status_json, reported_at)
                    .await
            }
        }
    }

    pub(crate) async fn persist_client_update_result(
        &self,
        client_id: &str,
        result_json: &str,
        reported_at: &str,
        attempt_id: &str,
        rollout_id: Option<&str>,
        release_id: Option<&str>,
        command_id: Option<&str>,
        ok: Option<bool>,
        verified: Option<bool>,
        rolled_back: bool,
        from_version: Option<&str>,
        attempted_version: Option<&str>,
        reason: Option<&str>,
    ) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => {
                db.persist_client_update_result(
                    client_id,
                    result_json,
                    reported_at,
                    attempt_id,
                    rollout_id,
                    release_id,
                    command_id,
                    ok,
                    verified,
                    rolled_back,
                    from_version,
                    attempted_version,
                    reason,
                )
                .await
            }
        }
    }

    pub(crate) async fn find_client_id_by_auth_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<String>, String> {
        match self {
            Self::Postgres(db) => db.find_client_id_by_auth_token_hash(token_hash).await,
        }
    }

    pub(crate) async fn insert_client_release(
        &self,
        row: &crate::postgres::ClientReleaseRow,
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.insert_client_release(row).await,
        }
    }

    pub(crate) async fn list_client_releases(
        &self,
    ) -> Result<Vec<crate::postgres::ClientReleaseRow>, String> {
        match self {
            Self::Postgres(db) => db.list_client_releases().await,
        }
    }

    pub(crate) async fn get_client_release(
        &self,
        id: &str,
    ) -> Result<Option<crate::postgres::ClientReleaseRow>, String> {
        match self {
            Self::Postgres(db) => db.get_client_release(id).await,
        }
    }

    pub(crate) async fn get_client_release_by_sha256(
        &self,
        sha256: &str,
    ) -> Result<Option<crate::postgres::ClientReleaseRow>, String> {
        match self {
            Self::Postgres(db) => db.get_client_release_by_sha256(sha256).await,
        }
    }

    pub(crate) async fn delete_client_release(&self, id: &str) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.delete_client_release(id).await,
        }
    }

    pub(crate) async fn release_referenced_by_active_rollout(
        &self,
        release_id: &str,
    ) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.release_referenced_by_active_rollout(release_id).await,
        }
    }

    pub(crate) async fn insert_client_rollout(
        &self,
        row: &crate::postgres::ClientRolloutRow,
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.insert_client_rollout(row).await,
        }
    }

    pub(crate) async fn update_client_rollout(
        &self,
        row: &crate::postgres::ClientRolloutRow,
    ) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.update_client_rollout(row).await,
        }
    }

    pub(crate) async fn list_client_rollouts(
        &self,
    ) -> Result<Vec<crate::postgres::ClientRolloutRow>, String> {
        match self {
            Self::Postgres(db) => db.list_client_rollouts().await,
        }
    }

    pub(crate) async fn get_client_rollout(
        &self,
        id: &str,
    ) -> Result<Option<crate::postgres::ClientRolloutRow>, String> {
        match self {
            Self::Postgres(db) => db.get_client_rollout(id).await,
        }
    }

    pub(crate) async fn get_active_client_rollout(
        &self,
    ) -> Result<Option<crate::postgres::ClientRolloutRow>, String> {
        match self {
            Self::Postgres(db) => db.get_active_client_rollout().await,
        }
    }

    pub(crate) async fn get_latest_completed_client_rollout(
        &self,
    ) -> Result<Option<crate::postgres::ClientRolloutRow>, String> {
        match self {
            Self::Postgres(db) => db.get_latest_completed_client_rollout().await,
        }
    }

    async fn list_client_admin_users(
        &self,
        client_id: &str,
    ) -> Result<Option<(bool, Vec<crate::records::ClientAdminUser>)>, String> {
        match self {
            Self::Postgres(db) => db.list_client_admin_users(client_id).await,
        }
    }

    async fn create_virtual_client(&self, id: &str, name: &str) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.create_virtual_client(id, name).await,
        }
    }

    async fn get_virtual_client(&self, id: &str) -> Result<Option<(String, bool)>, String> {
        match self {
            Self::Postgres(db) => db.get_virtual_client(id).await,
        }
    }

    async fn is_virtual_client(&self, id: &str) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.is_virtual_client(id).await,
        }
    }

    async fn update_virtual_client_name(&self, id: &str, name: &str) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.update_virtual_client_name(id, name).await,
        }
    }

    async fn set_virtual_client_layout(&self, id: &str, layout_id: &str) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.set_virtual_client_layout(id, layout_id).await,
        }
    }

    async fn set_client_display_count(
        &self,
        client_id: &str,
        requested: Option<i64>,
    ) -> Result<Option<(i64, i64)>, String> {
        match self {
            Self::Postgres(db) => db.set_client_display_count(client_id, requested).await,
        }
    }

    pub(crate) async fn client_exists(&self, client_id: &str) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.client_exists(client_id).await,
        }
    }

    pub(crate) async fn insert_diagnostics_bundle(
        &self,
        bundle_id: &str,
        client_id: &str,
        command_id: Option<&str>,
        filename: &str,
        size_bytes: i64,
        sha256: &str,
        created_at: &str,
        expires_at: &str,
        requested_by: Option<&str>,
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => {
                db.insert_diagnostics_bundle(
                    bundle_id,
                    client_id,
                    command_id,
                    filename,
                    size_bytes,
                    sha256,
                    created_at,
                    expires_at,
                    requested_by,
                )
                .await
            }
        }
    }

    pub(crate) async fn list_diagnostics_bundles(
        &self,
        client_id: &str,
        limit: i64,
    ) -> Result<Vec<crate::postgres::ClientDiagnosticsBundleRow>, String> {
        match self {
            Self::Postgres(db) => db.list_diagnostics_bundles(client_id, limit).await,
        }
    }

    pub(crate) async fn get_diagnostics_bundle(
        &self,
        client_id: &str,
        bundle_id: &str,
    ) -> Result<Option<crate::postgres::ClientDiagnosticsBundleRow>, String> {
        match self {
            Self::Postgres(db) => db.get_diagnostics_bundle(client_id, bundle_id).await,
        }
    }

    pub(crate) async fn delete_diagnostics_bundle(
        &self,
        client_id: &str,
        bundle_id: &str,
    ) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.delete_diagnostics_bundle(client_id, bundle_id).await,
        }
    }

    pub(crate) async fn list_expired_diagnostics_bundles(
        &self,
        client_id: &str,
        now: &str,
    ) -> Result<Vec<crate::postgres::ClientDiagnosticsBundleRow>, String> {
        match self {
            Self::Postgres(db) => db.list_expired_diagnostics_bundles(client_id, now).await,
        }
    }

    pub(crate) async fn list_all_expired_diagnostics_bundles(
        &self,
        now: &str,
    ) -> Result<Vec<crate::postgres::ClientDiagnosticsBundleRow>, String> {
        match self {
            Self::Postgres(db) => db.list_all_expired_diagnostics_bundles(now).await,
        }
    }

    pub(crate) async fn list_overflow_diagnostics_bundles(
        &self,
        client_id: &str,
        keep: i64,
    ) -> Result<Vec<crate::postgres::ClientDiagnosticsBundleRow>, String> {
        match self {
            Self::Postgres(db) => db.list_overflow_diagnostics_bundles(client_id, keep).await,
        }
    }

    pub(crate) async fn diagnostics_command_requester(
        &self,
        client_id: &str,
        command_id: &str,
    ) -> Result<Option<String>, String> {
        match self {
            Self::Postgres(db) => db.diagnostics_command_requester(client_id, command_id).await,
        }
    }

    async fn set_client_touch_binding(&self, client_id: &str, binding_json: &str) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.set_client_touch_binding(client_id, binding_json).await,
        }
    }

    pub(crate) async fn set_display_layout(
        &self,
        client_id: &str,
        display_index: i64,
        layout_id: Option<&str>,
    ) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.set_display_layout(client_id, display_index, layout_id).await,
        }
    }

    async fn set_display_orientation(
        &self,
        client_id: &str,
        display_index: i64,
        orientation: &str,
    ) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.set_display_orientation(client_id, display_index, orientation).await,
        }
    }

    async fn clear_client_display_command(&self, client_id: &str, display_index: i64) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.clear_client_display_command(client_id, display_index).await,
        }
    }

    async fn list_client_heartbeats(
        &self,
        client_id: &str,
        limit: i64,
    ) -> Result<Vec<(String, Option<f64>, Option<f64>, Option<i64>, Option<i64>, Option<i64>, Option<i64>, Option<i64>)>, String> {
        match self {
            Self::Postgres(db) => db.list_client_heartbeats(client_id, limit).await,
        }
    }

    async fn delete_client_history(&self, client_id: &str) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.delete_client_history(client_id).await,
        }
    }

    async fn insert_interactive_submission(
        &self,
        client_id: &str,
        client_address: Option<&str>,
        interactive_layout_id: Option<&str>,
        interactive_layout_name: Option<&str>,
        widget_id: &str,
        widget_type: &str,
        widget_label: Option<&str>,
        payload_json: &str,
        collected_at: &str,
    ) -> Result<i64, String> {
        match self {
            Self::Postgres(db) => db.insert_interactive_submission(
                client_id, client_address, interactive_layout_id, interactive_layout_name,
                widget_id, widget_type, widget_label, payload_json, collected_at,
            ).await,
        }
    }

    async fn list_interactive_submissions(
        &self,
        limit: i64,
        client_filter: Option<&str>,
        page_filter: Option<&str>,
        status_filter: Option<&str>,
    ) -> Result<Vec<serde_json::Value>, String> {
        match self {
            Self::Postgres(db) => db.list_interactive_submissions(limit, client_filter, page_filter, status_filter).await,
        }
    }

    async fn count_interactive_submissions(&self, status_filter: Option<&str>) -> Result<i64, String> {
        match self {
            Self::Postgres(db) => db.count_interactive_submissions(status_filter).await,
        }
    }

    async fn update_interactive_submission_sync_status(
        &self,
        ids: &[i64],
        status: &str,
        message: Option<&str>,
        sheet_id: Option<&str>,
    ) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.update_interactive_submission_sync_status(ids, status, message, sheet_id).await,
        }
    }

    async fn delete_interactive_submissions(&self, ids: &[i64]) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.delete_interactive_submissions(ids).await,
        }
    }

    pub(crate) async fn list_templates(&self) -> Result<Vec<TemplateMeta>, String> {
        match self {
            Self::Postgres(db) => db.list_templates().await,
        }
    }

    pub(crate) async fn get_template(&self, id: &str) -> Result<Option<String>, String> {
        match self {
            Self::Postgres(db) => db.get_template(id).await,
        }
    }

    async fn save_template(
        &self,
        id: &str,
        name: &str,
        category: &str,
        is_builtin: bool,
        layout_json: &str,
        created_at: &str,
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.save_template(id, name, category, is_builtin, layout_json, created_at).await,
        }
    }

    pub(crate) async fn save_page_template(
        &self,
        id: &str,
        name: &str,
        category: &str,
        is_builtin: bool,
        layout_json: &str,
        stamp: &str,
        template_type: &str,
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.save_page_template(id, name, category, is_builtin, layout_json, stamp, template_type).await,
        }
    }

    pub(crate) async fn get_template_meta(&self, id: &str) -> Result<Option<crate::models::TemplateMeta>, String> {
        match self {
            Self::Postgres(db) => db.get_template_meta(id).await,
        }
    }

    async fn delete_template(&self, id: &str) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.delete_template(id).await,
        }
    }

    pub(crate) async fn list_widget_presets(
        &self,
        widget_type: Option<&str>,
    ) -> Result<Vec<WidgetPresetMeta>, String> {
        match self {
            Self::Postgres(db) => db.list_widget_presets(widget_type).await,
        }
    }

    async fn get_widget_preset(&self, id: &str) -> Result<Option<WidgetPreset>, String> {
        match self {
            Self::Postgres(db) => db.get_widget_preset(id).await,
        }
    }

    async fn create_widget_preset(
        &self,
        id: &str,
        name: &str,
        widget_type: &str,
        props_json: &str,
        now: &str,
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db
                .create_widget_preset(id, name, widget_type, props_json, now)
                .await,
        }
    }

    async fn update_widget_preset(
        &self,
        id: &str,
        name: &str,
        widget_type: &str,
        props_json: &str,
        now: &str,
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db
                .update_widget_preset(id, name, widget_type, props_json, now)
                .await,
        }
    }

    async fn delete_widget_preset(&self, id: &str) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.delete_widget_preset(id).await,
        }
    }

    async fn upsert_widget_preset_asset(&self, asset: &WidgetPresetAsset) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.upsert_widget_preset_asset(asset).await,
        }
    }

    async fn delete_widget_preset_asset(
        &self,
        preset_id: &str,
        id: &str,
    ) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.delete_widget_preset_asset(preset_id, id).await,
        }
    }

    async fn list_layout_folders(&self) -> Result<Vec<LayoutFolder>, String> {
        match self {
            Self::Postgres(db) => db.list_layout_folders().await,
        }
    }

    async fn get_layout_folder(&self, id: &str) -> Result<Option<LayoutFolder>, String> {
        match self {
            Self::Postgres(db) => db.get_layout_folder(id).await,
        }
    }

    async fn save_layout_folder(&self, folder: &LayoutFolder) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.save_layout_folder(folder).await,
        }
    }

    async fn delete_layout_folder(&self, id: &str) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.delete_layout_folder(id).await,
        }
    }

    pub(crate) async fn list_layouts(&self) -> Result<Vec<Layout>, String> {
        match self {
            Self::Postgres(db) => db.list_layouts().await,
        }
    }

    pub(crate) async fn save_layout(&self, layout: &Layout) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.save_layout(layout).await,
        }
    }

    async fn delete_layout(&self, id: &str) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.delete_layout(id).await,
        }
    }

    pub(crate) async fn list_schedules(&self) -> Result<Vec<ScheduleEntry>, String> {
        match self {
            Self::Postgres(db) => db.list_schedules().await,
        }
    }

    async fn create_schedule(&self, entry: &ScheduleEntry) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.create_schedule(entry).await,
        }
    }

    async fn get_schedule(&self, id: &str) -> Result<Option<ScheduleEntry>, String> {
        match self {
            Self::Postgres(db) => db.get_schedule(id).await,
        }
    }

    async fn update_schedule(&self, entry: &ScheduleEntry) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.update_schedule(entry).await,
        }
    }

    async fn delete_schedule(&self, id: &str) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.delete_schedule(id).await,
        }
    }

    pub(crate) async fn log_schedule_run(
        &self,
        schedule_id: &str,
        action: &str,
        target: &str,
        success: bool,
        message: Option<&str>,
        occurred_at: &str,
    ) -> Result<i64, String> {
        match self {
            Self::Postgres(db) => db
                .log_schedule_run(schedule_id, action, target, success, message, occurred_at)
                .await,
        }
    }

    pub(crate) async fn record_audit_event(
        &self,
        actor: Option<&str>,
        role: Option<&str>,
        event_type: &str,
        target: Option<&str>,
        outcome: &str,
        detail: Option<&str>,
        occurred_at: &str,
    ) -> Result<i64, String> {
        match self {
            Self::Postgres(db) => db
                .record_audit_event(actor, role, event_type, target, outcome, detail, occurred_at)
                .await,
        }
    }

    pub(crate) async fn list_audit_events(
        &self,
        limit: i64,
    ) -> Result<Vec<crate::models::AuditEvent>, String> {
        match self {
            Self::Postgres(db) => db.list_audit_events(limit).await,
        }
    }
    async fn list_schedule_runs(&self, limit: i64) -> Result<Vec<crate::models::ScheduleRun>, String> {
        match self {
            Self::Postgres(db) => db.list_schedule_runs(limit).await,
        }
    }

    pub(crate) async fn latest_schedule_run(
        &self,
        schedule_id: &str,
    ) -> Result<Option<crate::models::ScheduleRun>, String> {
        match self {
            Self::Postgres(db) => db.latest_schedule_run(schedule_id).await,
        }
    }

    async fn ensure_news_feed_registered(&self, url: &str) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.ensure_news_feed_registered(url).await.map(|_| ()),
        }
    }

    async fn get_news_feed(&self, url: &str) -> Result<Option<crate::models::NewsFeed>, String> {
        match self {
            Self::Postgres(db) => db.get_news_feed(url).await,
        }
    }

    pub(crate) async fn list_news_feeds(&self) -> Result<Vec<crate::models::NewsFeed>, String> {
        match self {
            Self::Postgres(db) => db.list_news_feeds().await,
        }
    }

    pub(crate) async fn upsert_news_feed(
        &self,
        url: &str,
        title: &str,
        headlines_json: &str,
        etag: Option<&str>,
        last_modified: Option<&str>,
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.upsert_news_feed(url, title, headlines_json, etag, last_modified).await,
        }
    }

    pub(crate) async fn mark_news_feed_fetched(&self, url: &str, fetched_at: &str) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.mark_news_feed_fetched(url, fetched_at).await,
        }
    }

    pub(crate) async fn record_news_feed_error(&self, url: &str, error: &str) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.record_news_feed_error(url, error).await,
        }
    }

    pub(crate) async fn get_layout(&self, id: &str) -> Result<Option<Layout>, String> {
        match self {
            Self::Postgres(db) => db.get_layout(id).await,
        }
    }

    pub(crate) async fn get_published_layout(&self, id: &str) -> Result<Option<Layout>, String> {
        match self {
            Self::Postgres(db) => db.get_published_layout(id).await,
        }
    }

    pub(crate) async fn publish_layout_revision(&self, layout: &Layout, published_by: Option<&str>) -> Result<crate::models::LayoutRevision, String> {
        match self {
            Self::Postgres(db) => db.publish_layout_revision(layout, published_by).await,
        }
    }

    pub(crate) async fn list_layout_revisions(&self, id: &str) -> Result<Vec<crate::models::LayoutRevision>, String> {
        match self {
            Self::Postgres(db) => db.list_layout_revisions(id).await,
        }
    }

    pub(crate) async fn get_display_config(
        &self,
        client_id: &str,
        display_index: i64,
    ) -> Result<(Option<String>, String), String> {
        match self {
            Self::Postgres(db) => db.get_display_config(client_id, display_index).await,
        }
    }

        async fn list_client_display_blacklist(&self, client_id: &str) -> Result<Vec<String>, String> {
            match self {
                Self::Postgres(db) => db.list_client_display_blacklist(client_id).await,
            }
        }

    pub(crate) async fn list_client_displays_from_db(
        &self,
        client_id: &str,
    ) -> Result<(bool, Option<String>, Vec<crate::records::ClientDisplayRecord>), String> {
        match self {
            Self::Postgres(db) => db.list_client_displays(client_id).await,
        }
    }

    pub(crate) async fn list_client_displays(
        &self,
        client_id: &str,
    ) -> Result<(bool, Option<String>, Vec<crate::records::ClientDisplayRecord>), String> {
        let (is_virtual, layout, mut displays) = self.list_client_displays_from_db(client_id).await?;
        crate::heartbeat_buffer::overlay_display_last_seen(client_id, &mut displays);
        Ok((is_virtual, layout, displays))
    }

    pub(crate) async fn get_layout_sets_for_layouts(
        &self,
        layout_ids: &[String],
    ) -> Result<std::collections::HashMap<String, LayoutSetWithItems>, String> {
        match self {
            Self::Postgres(db) => db.get_layout_sets_for_layouts(layout_ids).await,
        }
    }

    async fn list_layout_sets(&self) -> Result<Vec<LayoutSetSummary>, String> {
        match self {
            Self::Postgres(db) => db.list_layout_sets().await,
        }
    }

    pub(crate) async fn get_refresh_epoch(&self) -> Result<i64, String> {
        match self {
            Self::Postgres(db) => db.get_refresh_epoch().await,
        }
    }

    pub(crate) async fn bump_refresh_epoch(&self) -> Result<i64, String> {
        match self {
            Self::Postgres(db) => db.bump_refresh_epoch().await,
        }
    }

    pub(crate) async fn get_layout_set(&self, id: &str) -> Result<Option<LayoutSetWithItems>, String> {
        match self {
            Self::Postgres(db) => db.get_layout_set(id).await,
        }
    }

    async fn create_layout_set(&self, set: &LayoutSetWithItems) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.create_layout_set(set).await,
        }
    }

    async fn update_layout_set(&self, set: &LayoutSetWithItems) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.update_layout_set(set).await,
        }
    }

    async fn delete_layout_set(&self, id: &str) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.delete_layout_set(id).await,
        }
    }

    async fn replace_layout_set_entries(
        &self,
        layout_set_id: &str,
        entries: Vec<LayoutSetEntry>,
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.replace_layout_set_entries(layout_set_id, entries).await,
        }
    }

    async fn delete_virtual_client(&self, id: &str) -> Result<bool, String> {
        let deleted = match self {
            Self::Postgres(db) => db.delete_virtual_client(id).await,
        }?;
        if deleted {
            crate::heartbeat_buffer::invalidate_client(id);
            crate::pg_notify::invalidate_client_auth(id).await;
        }
        Ok(deleted)
    }

    pub(crate) async fn delete_client(&self, id: &str) -> Result<bool, String> {
        crate::client_diagnostics::delete_client_bundle_files(self, id).await;
        let deleted = match self {
            Self::Postgres(db) => db.delete_client(id).await,
        }?;
        if deleted {
            crate::heartbeat_buffer::invalidate_client(id);
            crate::pg_notify::invalidate_client_auth(id).await;
        }
        Ok(deleted)
    }

    pub(crate) async fn queue_client_command(
        &self,
        client_id: &str,
        action: &str,
        payload: Option<&str>,
        requested_at: &str,
        requested_by: Option<&str>,
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.queue_client_command(client_id, action, payload, requested_at, requested_by).await,
        }
    }

    pub(crate) async fn queue_client_command_with_ttl(
        &self,
        client_id: &str,
        action: &str,
        payload: Option<&str>,
        requested_at: &str,
        requested_by: Option<&str>,
        ttl_seconds: i64,
    ) -> Result<String, String> {
        match self {
            Self::Postgres(db) => {
                db.queue_client_command_with_ttl(
                    client_id,
                    action,
                    payload,
                    requested_at,
                    requested_by,
                    ttl_seconds,
                )
                .await
            }
        }
    }

    pub(crate) async fn claim_next_client_command(
        &self,
        client_id: &str,
        now: &str,
    ) -> Result<Option<crate::postgres::ClientCommandLogRow>, String> {
        match self {
            Self::Postgres(db) => db.claim_next_client_command(client_id, now).await,
        }
    }

    pub(crate) async fn finish_client_command_result(
        &self,
        client_id: &str,
        command_id: Option<&str>,
        ok: bool,
        result_json: &str,
        finished_at: &str,
    ) -> Result<Option<String>, String> {
        match self {
            Self::Postgres(db) => {
                db.finish_client_command_result(client_id, command_id, ok, result_json, finished_at)
                    .await
            }
        }
    }

    pub(crate) async fn list_client_command_history(
        &self,
        client_id: &str,
        limit: i64,
    ) -> Result<Vec<crate::postgres::ClientCommandLogRow>, String> {
        match self {
            Self::Postgres(db) => db.list_client_command_history(client_id, limit).await,
        }
    }

    pub(crate) async fn cancel_queued_client_command(
        &self,
        client_id: &str,
        command_id: &str,
        now: &str,
    ) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db.cancel_queued_client_command(client_id, command_id, now).await,
        }
    }

    async fn ack_client_command(&self, client_id: &str) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.ack_client_command(client_id).await,
        }
    }

    pub(crate) async fn get_client_command(
        &self,
        client_id: &str,
    ) -> Result<Option<(String, String, Option<String>, String, Option<String>)>, String> {
        match self {
            Self::Postgres(db) => db.get_client_command(client_id).await,
        }
    }

    pub(crate) async fn get_client_display_enabled(
        &self,
        client_id: &str,
        display_index: i64,
    ) -> Result<Option<bool>, String> {
        match self {
            Self::Postgres(db) => db.get_client_display_enabled(client_id, display_index).await,
        }
    }

    #[allow(dead_code)]
    async fn delete_client_command_if_requested_at(
        &self,
        client_id: &str,
        requested_at: &str,
    ) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.delete_client_command_if_requested_at(client_id, requested_at).await,
        }
    }

    async fn clear_client_command(&self, client_id: &str) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.clear_client_command(client_id).await,
        }
    }

    async fn get_display_control(
        &self,
        client_id: &str,
        display_index: i64,
    ) -> Result<Option<(Option<String>, Option<String>, Option<i64>, Option<i64>, Option<f64>, bool, String, String)>, String> {
        match self {
            Self::Postgres(db) => db.get_display_control(client_id, display_index).await,
        }
    }

    async fn set_display_control_method(
        &self,
        client_id: &str,
        display_index: i64,
        method: &str,
    ) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.set_display_control_method(client_id, display_index, method).await,
        }
    }

    async fn persist_display_watchdog_health(
        &self,
        client_id: &str,
        samples: &[crate::display_watchdog::WatchdogDisplayHealth],
    ) -> Result<(), String> {
        match self {
            Self::Postgres(db) => db.persist_display_watchdog_health(client_id, samples).await,
        }
    }

    async fn get_display_watchdog_static(
        &self,
        client_id: &str,
        display_index: i64,
    ) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => Ok(db
                .get_display_watchdog_static(client_id, display_index)
                .await?
                .unwrap_or(false)),
        }
    }

    async fn set_display_watchdog_static(
        &self,
        client_id: &str,
        display_index: i64,
        watchdog_static: bool,
    ) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => {
                db.set_display_watchdog_static(client_id, display_index, watchdog_static)
                    .await
            }
        }
    }

    async fn get_display_watchdog_state(
        &self,
        client_id: &str,
        display_index: i64,
    ) -> Result<Option<(Option<String>, Option<String>, Option<String>, bool, Option<String>)>, String>
    {
        match self {
            Self::Postgres(db) => db.get_display_watchdog_state(client_id, display_index).await,
        }
    }

    async fn publish_scene_assignments(
        &self,
        client_id: &str,
        assignments: &[(i64, Option<String>)],
    ) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.publish_scene_assignments(client_id, assignments).await,
        }
    }

    async fn get_scene(
        &self,
        scene_id: &str,
    ) -> Result<Option<(String, String, Option<String>, String, String, Vec<(i64, Option<String>)>)>, String> {
        match self {
            Self::Postgres(db) => db.get_scene(scene_id).await,
        }
    }

    async fn list_scene_ids(&self) -> Result<Vec<String>, String> {
        match self {
            Self::Postgres(db) => db.list_scene_ids().await,
        }
    }

    async fn save_scene(
        &self,
        id: &str,
        name: &str,
        description: Option<&str>,
        timestamp: &str,
        assignments: &[(i64, Option<String>)],
        update: bool,
    ) -> Result<bool, String> {
        match self {
            Self::Postgres(db) => db
                .save_scene(id, name, description, timestamp, assignments, update)
                .await,
        }
    }

    async fn delete_scene(&self, scene_id: &str) -> Result<usize, String> {
        match self {
            Self::Postgres(db) => db.delete_scene(scene_id).await,
        }
    }
}

pub fn router(runtime_state: RuntimeState) -> Router {
    let auth = crate::auth::AuthState::from_env();
    let auth_repository = runtime_state.auth_repository.clone();
    auth.load_from_repository(auth_repository.clone());
    let auth_app = crate::auth::AuthAppState {
        auth: auth.clone(),
        repository: auth_repository,
    };
    crate::middleware::spawn_gc(auth.clone());
    let files_limiter = std::sync::Arc::new(crate::rate_limit::RateLimiter::new());
    let rate_limit_state = RateLimitLayerState {
        limiter: files_limiter,
        runtime_state: runtime_state.clone(),
    };
    let metrics = runtime_state.metrics.clone();

    Router::new()
        .route("/api/emergency/templates", get(crate::emergency::list_templates))
        .route(
            "/api/emergency/alerts",
            get(crate::emergency::list_alerts)
                .post(crate::emergency::trigger_alert)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/emergency/alerts/{id}/clear",
            post(crate::emergency::clear_alert),
        )
        .route(
            "/api/emergency/alerts/{id}/status",
            get(crate::emergency::alert_status),
        )
        .route(
            "/api/clients/{id}/emergency-ack",
            post(crate::emergency::post_ack).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/emergency/webhook",
            post(crate::emergency_webhook::ingest_webhook)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/emergency/webhook/{id}",
            post(crate::emergency_webhook::ingest_webhook_with_id)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/emergency/webhooks",
            get(crate::emergency_webhook::list_webhooks)
                .post(crate::emergency_webhook::create_webhook)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/emergency/webhooks/{id}",
            axum::routing::patch(crate::emergency_webhook::patch_webhook)
                .delete(crate::emergency_webhook::delete_webhook)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/emergency/webhooks/{id}/rotate",
            post(crate::emergency_webhook::rotate_webhook),
        )
        .route(
            "/api/emergency/cap-feeds",
            get(crate::emergency_cap::list_feeds)
                .post(crate::emergency_cap::create_feed)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/emergency/cap-feeds/status",
            get(crate::emergency_cap::feed_status),
        )
        .route(
            "/api/emergency/cap-feeds/{id}",
            get(crate::emergency_cap::get_feed)
                .patch(crate::emergency_cap::patch_feed)
                .delete(crate::emergency_cap::delete_feed)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/emergency/cap-feeds/{id}/test",
            post(crate::emergency_cap::test_fetch),
        )
        .route("/api/layouts", get(list_layouts).post(create_layout))
        .route(
            "/api/layouts/approvals",
            get(crate::layout_approvals::list_approvals),
        )
        .route(
            "/api/layouts/approvals/{id}",
            get(crate::layout_approvals::get_approval),
        )
        .route(
            "/api/layouts/approvals/{id}/approve",
            post(crate::layout_approvals::approve_approval),
        )
        .route(
            "/api/layouts/approvals/{id}/reject",
            post(crate::layout_approvals::reject_approval),
        )
        .route(
            "/api/layouts/approvals/{id}/withdraw",
            post(crate::layout_approvals::withdraw_approval),
        )
        .route(
            "/api/layouts/approval-settings",
            get(crate::layout_approvals::get_approval_settings)
                .put(crate::layout_approvals::put_approval_settings)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/layout-folders",
            get(list_layout_folders)
                .post(create_layout_folder)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/layout-folders/{id}",
            put(update_layout_folder)
                .delete(delete_layout_folder)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route("/api/layouts/{id}/render", get(render_layout))
        .route("/api/layouts/{id}/player", get(get_player_layout))
        .route("/api/layouts/{id}/triggers", get(crate::show_on_trigger::preview_triggers))
        .route("/api/layouts/{id}/edit", get(get_edit_layout))
        // Phase 6 (0.1.12): the legacy in-core camera stream is gone; camera widgets use screentra.camera.
        .route("/camera-stream.mjpeg", get(legacy_route_gone))
        .route("/api/layouts/{id}/publish", post(publish_layout))
        .route("/api/layouts/{id}/revisions", get(list_layout_revisions))
        .route("/api/layouts/{id}/revision-history", get(crate::interactive_data::revision_list_handler))
        .route("/api/layouts/{id}/revisions/{revision}", get(crate::interactive_data::revision_get_handler))
        .route("/api/layouts/{id}/revisions/{revision}/diff", get(crate::interactive_data::revision_diff_handler))
        .route("/api/layouts/{id}/revisions/{revision}/restore-draft", post(crate::interactive_data::restore_draft_handler))
        .route("/api/layouts/{id}/rollback", post(rollback_layout))
        .route(
            "/api/layouts/{id}/data-binding",
            get(crate::interactive_data::get_binding_handler).put(crate::interactive_data::put_binding_handler),
        )
        .route("/api/layouts/{id}/test-submit", post(crate::destinations::test_submit_handler))
        .route("/api/layouts/{id}/deliveries", get(crate::destinations::deliveries_handler))
        .route("/api/deliveries/{id}/retry", post(crate::destinations::retry_handler))
        .route(
            "/api/destinations/google",
            get(crate::destinations::google_get_handler).put(crate::destinations::google_put_handler).delete(crate::destinations::google_delete_handler),
        )
        .route("/api/destinations/google/check", post(crate::destinations::google_check_handler))
        .route("/api/data/tables", get(crate::interactive_data::list_tables_handler).post(crate::interactive_data::create_table_handler))
        .route("/api/data/display/preview", get(crate::interactive_data::display::preview))
        .route("/api/data/display/player", get(crate::interactive_data::display::player))
        .route("/api/data/display/player/update", post(crate::interactive_data::display::player_update))
        .route("/api/data/display/lookup", get(crate::interactive_data::lookup::player))
        .route("/api/data/display/lookup/preview", get(crate::interactive_data::lookup::preview))
        .route("/api/data/display/triggers", get(crate::show_on_trigger::player_triggers))
        .route("/api/data/trigger-catalog", get(crate::show_on_trigger::editor_catalog))
        .route("/api/data/templates", get(crate::interactive_data::templates_handler))
        .route("/api/data/tables/from-layout", post(crate::interactive_data::from_layout_handler))
        .route("/api/data/legacy/sync", post(crate::interactive_data::legacy_sync_handler))
        .route(
            "/api/data/tables/{id}",
            get(crate::interactive_data::get_table_handler)
                .patch(crate::interactive_data::patch_table_handler)
                .delete(crate::interactive_data::archive_table_handler),
        )
        .route("/api/data/tables/{id}/restore", post(crate::interactive_data::restore_table_handler))
        .route("/api/data/tables/{id}/purge", post(crate::interactive_data::purge_table_handler))
        .route("/api/data/tables/{id}/delete", post(crate::interactive_data::request_table_deletion_handler))
        .route("/api/data/tables/{id}/fields", post(crate::interactive_data::add_field_handler))
        .route("/api/data/tables/{id}/fields/{field}", axum::routing::patch(crate::interactive_data::patch_field_handler))
        .route("/api/data/tables/{id}/fields/{field}/hide", post(crate::interactive_data::hide_field_handler))
        .route("/api/data/tables/{id}/fields/{field}/restore", post(crate::interactive_data::restore_field_handler))
        .route("/api/data/tables/{id}/fields/{field}/convert-preview", post(crate::interactive_data::convert_preview_handler))
        .route("/api/data/tables/{id}/fields/{field}/convert", post(crate::interactive_data::convert_handler))
        .route("/api/data/tables/{id}/versions", get(crate::interactive_data::versions_handler))
        .route("/api/data/tables/{id}/versions/{version}/diff", get(crate::interactive_data::version_diff_handler))
        .route("/api/data/tables/{id}/history", get(crate::interactive_data::history_handler))
        .route("/api/data/tables/{id}/used-by", get(crate::interactive_data::used_by_handler))
        .route(
            "/api/data/tables/{id}/records",
            get(crate::interactive_data::records_handler)
                .post(crate::interactive_data::create_record_handler)
                .delete(crate::interactive_data::delete_records_handler),
        )
        .route("/api/data/tables/{id}/records/{record}", axum::routing::patch(crate::interactive_data::update_record_handler))
        .route("/api/data/tables/{id}/import/preview", post(crate::interactive_data::import_preview_handler))
        .route("/api/data/tables/{id}/import", post(crate::interactive_data::import_handler))
        .route("/api/data/tables/{id}/unmatched", get(crate::interactive_data::unmatched_handler))
        .route("/api/data/tables/{id}/unmatched/promote", post(crate::interactive_data::promote_handler))
        .route("/api/data/tables/{id}/export.csv", get(crate::interactive_data::export_handler))
        .route("/api/data/tables/{id}/reporting-settings", axum::routing::patch(crate::interactive_data::reporting::reporting_settings_handler))
        .route("/api/data/tables/{id}/reports", get(crate::interactive_data::reporting::reports_handler).delete(crate::interactive_data::reporting::clear_reports_handler))
        .route("/api/data/tables/{id}/reports/export.csv", get(crate::interactive_data::reporting::reports_export_handler))
        .route("/api/data/tables/{id}/form-layout", post(crate::interactive_data::form_layout_handler))
        .route(
            "/api/data/submit",
            post(crate::interactive_data::submit_handler)
                .layer(DefaultBodyLimit::max(crate::interactive_data::MAX_SUBMIT_BODY_BYTES)),
        )
        .route("/api/layouts/{id}/propagation", get(layout_propagation_status))
        .route(
            "/api/layouts/{id}",
            get(get_layout).put(update_layout).delete(delete_layout),
        )
        .route("/api/displays", get(list_displays))
        .route(
            "/api/display-state",
            get(get_display_state)
                .put(set_display_state)
                .layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/api/display-state/{display}",
            get(get_display_state_for_display).delete(delete_display_state),
        )
        .route("/api/system", get(system_status))
        .route("/api/addons", get(list_addons).post(install_addon))
        .route(
            "/api/addons/execution/approvals",
            get(list_addon_execution_approvals).post(create_addon_execution_approval),
        )
        .route(
            "/api/addons/execution/approvals/{id}",
            get(get_addon_execution_approval),
        )
        .route(
            "/api/addons/execution/approvals/{id}/capabilities",
            patch(update_addon_execution_capabilities),
        )
        .route(
            "/api/addons/execution/approvals/{id}/approve",
            post(approve_addon_execution_approval),
        )
        .route(
            "/api/addons/execution/approvals/{id}/revoke",
            post(revoke_addon_execution_approval),
        )
        .route(
            "/api/addons/execution/approvals/{id}/targets/{target}/approve",
            post(approve_addon_execution_target),
        )
        .route(
            "/api/addons/execution/approvals/{id}/targets/{target}/revoke",
            post(revoke_addon_execution_target),
        )
        .route("/api/addons/widget-types", get(list_addon_widget_types))
        // v2 add-on packages (Phase 1). `_v2` cannot be an add-on id, so these
        // routes never shadow the v1 `/api/addons/{id}/...` routes.
        .route("/api/addons/_v2", get(addon_v2::list_v2))
        .route("/api/addons/_v2/trust", get(addon_v2::trust_v2))
        .route(
            "/api/addons/_v2/package",
            post(addon_v2::upload_v2).layer(DefaultBodyLimit::max(addon_v2::UPLOAD_BODY_LIMIT)),
        )
        .route("/api/addons/_v2/{id}/enable", post(addon_v2::enable_v2))
        .route("/api/addons/_v2/_services", get(addon_v2::services_status_v2))
        .route("/api/addons/_v2/_cameras", get(addon_camera::cameras_list_v2))
        .route("/api/addons/_v2/_cameras/{camera}", put(addon_camera::camera_put_v2).delete(addon_camera::camera_delete_v2))
        .route("/api/addons/_v2/{id}/disable", post(addon_v2::disable_v2))
        .route("/api/addons/_v2/{id}/rollback", post(addon_v2::rollback_v2))
        .route(
            "/api/addons/_v2/{id}/approvals/{kind}",
            post(addon_v2::grant_approval_v2).delete(addon_v2::revoke_approval_v2),
        )
        .route("/api/addons/_v2/{id}", delete(addon_v2::remove_v2))
        // Sandboxed widget runtime (Phase 2a): descriptor for the host shell.  Answers 404
        // unless SCREENTRA_CAST_ADDON_WIDGETS is set.
        .route(
            "/api/addons/{addon_id}/widget",
            get(crate::addon_runtime::http::descriptor_handler),
        )
        // Phase 3: public provider channels of first-party add-ons; the gateway refuses anything else with 404.
        .route(
            "/api/addons/{addon_id}/public",
            get(crate::addon_runtime::http::public_descriptor_handler),
        )
        .route(
            "/api/addons/{addon_id}/public/{channel}",
            get(crate::addon_runtime::http::public_data_handler),
        )
        // Phase 6: a public channel answering an image (the traffic map) as raw bytes for `<img>`.
        .route(
            "/api/addons/{addon_id}/public/{channel}/image",
            get(crate::addon_runtime::http::public_image_handler),
        )
        // Phase 5: the constrained media channel of the camera add-on (auth + camera.view grant in the handler).
        .route("/api/addons/{addon_id}/media/{camera}", get(addon_camera::media_handler))
        .route("/api/addons/{addon_id}/media/{camera}/ticket", get(addon_camera::media_ticket_handler))
        .route(
            "/api/addons/package",
            post(upload_addon_package)
                .put(update_addon_package)
                .layer(DefaultBodyLimit::max(256 * 1024 * 1024)),
        )
        .route(
            "/api/addons/package/{id}/rollback",
            post(rollback_signed_client_package_handler),
        )
        // Trusted server services were never executable (EXECUTION_ENABLED was
        // always false) and their staging/runtime code was removed in Phase 0 of
        // the add-on revamp.  The routes remain for two releases and answer
        // with a clear "not available" instead of 404.
        .route(
            "/api/addons/trusted-service/stage",
            post(trusted_service_unavailable),
        )
        .route(
            "/api/addons/trusted-service/staged",
            get(list_trusted_service_stages),
        )
        .route(
            "/api/addons/trusted-service/staged/{id}",
            delete(trusted_service_unavailable),
        )
        .route(
            "/api/addons/trusted-service/staged/{id}/approve",
            post(trusted_service_unavailable),
        )
        .route(
            "/api/addons/trusted-service/runtime",
            get(list_trusted_service_runtime),
        )
        .route(
            "/api/addons/trusted-service/runtime/{id}/disable",
            post(trusted_service_unavailable),
        )
        // Generic add-on data endpoint scaffold (add-on revamp, Phase 0.4).  No
        // channel is registered yet, so every request is answered 404.
        .route(
            "/api/addons/{addon_id}/data/{channel}",
            get(get_addon_data_channel),
        )
        .route(
            "/api/addons/{addon_id}/storage/{storage_key}",
            get(get_addon_storage)
                .put(set_addon_storage)
                .delete(delete_addon_storage)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/addons/{id}/rollback",
            post(rollback_addon_handler),
        )
        .route("/api/addons/{id}/enable", post(enable_addon))
        .route("/api/addons/{id}/disable", post(disable_addon))
        .route("/api/addons/{id}", put(update_addon).delete(delete_addon))
        .route(
            "/api/scenes",
            get(list_scenes)
                .post(create_scene)
                .layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/api/scenes/{id}",
            get(get_scene)
                .put(update_scene)
                .delete(delete_scene)
                .layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/api/scenes/{id}/publish/{client_id}",
            post(publish_scene_to_client),
        )
        .route("/api/clients", get(connected_clients))
        .route(
            "/api/clients/register",
            post(register_client).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route("/api/clients/discovered", get(list_discovered_clients))
        .route(
            "/api/clients/discovered/{client_id}/dismiss",
            post(dismiss_discovered_client),
        )
        .route(
            "/api/clients/discovered/{client_id}/adopt",
            post(adopt_discovered_client).layer(DefaultBodyLimit::max(4 * 1024)),
        )
        .route("/api/clients/{id}/adopt", post(adopt_client))
        .route(
            "/api/clients/{id}/assignment",
            get(get_client_assignment)
                .put(set_client_assignment)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route("/api/clients/{id}/config", get(get_client_config))
        .route("/api/clients/{id}/prefetch", get(get_client_prefetch_summary))
        .route("/api/clients/{id}/addons", get(get_client_addons))
        .route(
            "/api/clients/{id}/addons/status",
            post(post_client_addon_status)
                .layer(DefaultBodyLimit::max(crate::addons::MAX_CLIENT_STATUS_BYTES)),
        )
        .route("/api/clients/{id}/addons/{addon_id}/package", get(get_client_addon_package))
        .route("/api/clients/{id}/update-check", get(get_client_update_check))
        .route(
            "/api/clients/{id}/theme",
            patch(set_client_theme).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/clients/{id}/site-tags",
            patch(set_client_site_tags).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/clients/{id}/update-ring",
            patch(crate::client_updates::set_client_ring).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/clients/update-ring-bulk",
            post(crate::client_updates::set_client_ring_bulk).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route("/api/client-releases", get(crate::client_updates::list_releases).post(crate::client_updates::upload_release).layer(crate::client_updates::upload_body_limit()))
        .route("/api/client-releases/{id}", delete(crate::client_updates::delete_release))
        .route("/api/client-rollouts", get(crate::client_updates::list_rollouts).post(crate::client_updates::start_rollout).layer(DefaultBodyLimit::max(16 * 1024)))
        .route("/api/client-rollouts/{id}/pause", post(crate::client_updates::pause_rollout_handler).layer(DefaultBodyLimit::max(16 * 1024)))
        .route("/api/client-rollouts/{id}/resume", post(crate::client_updates::resume_rollout))
        .route("/api/client-rollouts/{id}/promote", post(crate::client_updates::promote_rollout).layer(DefaultBodyLimit::max(16 * 1024)))
        .route("/api/client-rollouts/{id}/cancel", post(crate::client_updates::cancel_rollout).layer(DefaultBodyLimit::max(16 * 1024)))
        .route(
            "/api/clients/{id}/display-count",
            post(set_client_display_count).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/clients/{id}/touch-binding",
            post(set_client_touch_binding).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route("/api/clients/{id}/admin-users", get(get_client_admin_users))
        .route(
            "/api/clients/assign-bulk",
            post(bulk_assign_clients).layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .route(
            "/api/clients/command-bulk",
            post(bulk_command_clients).layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .route(
            "/api/clients/diagnostics",
            get(list_client_diagnostics)
                .post(save_client_diagnostics)
                .layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/api/clients/diagnostics/{filename}",
            get(download_client_diagnostics),
        )
        .route(
            "/api/clients/{id}/diagnostics-bundle",
            post(crate::client_diagnostics::upload_diagnostics_bundle)
                .layer(DefaultBodyLimit::max(crate::client_diagnostics::MAX_BUNDLE_BYTES)),
        )
        .route(
            "/api/clients/{id}/diagnostics-bundles",
            get(crate::client_diagnostics::list_diagnostics_bundles),
        )
        .route(
            "/api/clients/{id}/diagnostics-bundles/{bundle_id}",
            get(crate::client_diagnostics::download_diagnostics_bundle),
        )
        .route(
            "/api/clients/{id}/diagnostics-bundles/{bundle_id}/download",
            get(crate::client_diagnostics::download_diagnostics_bundle_alias),
        )
        .route("/api/clients/{id}/nudge", post(nudge_client))
        .route(
            "/api/clients/virtual",
            post(create_virtual_client).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/clients/{id}/virtual",
            get(get_virtual_client)
                .patch(update_virtual_client)
                .put(set_virtual_client_layout)
                .delete(delete_virtual_client)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route("/api/clients/{id}", delete(delete_client))
        .route(
            "/api/clients/{id}/history",
            get(get_client_history).delete(delete_client_history),
        )
        .route(
            "/api/clients/{id}/command",
            get(get_client_command)
                .post(set_client_command)
                .delete(clear_client_command)
                .layer(DefaultBodyLimit::max(MAX_CLIENT_COMMAND_PAYLOAD_BYTES)),
        )
        .route(
            "/api/clients/{id}/command/ack",
            post(acknowledge_client_command),
        )
        .route(
            "/api/clients/{id}/commands",
            get(list_client_commands),
        )
        .route(
            "/api/clients/{id}/commands/{command_id}",
            delete(cancel_client_command),
        )
        .route("/api/clients/{id}/displays", get(list_client_displays))
        .route(
            "/api/clients/{id}/player-capability/{index}",
            get(issue_player_capability),
        )
        .route(
            "/api/clients/{id}/displays/bulk-assign",
            post(bulk_assign_displays).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/clients/{id}/displays/{index}/control",
            get(get_client_display_control)
                .patch(set_client_display_control_method)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/clients/{id}/displays/{index}/orientation",
            patch(set_client_display_orientation).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/clients/{id}/displays/{index}/watchdog-static",
            patch(set_client_display_watchdog_static).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/clients/{id}/displays/{index}/config",
            get(get_client_display_config),
        )
        .route(
            "/api/clients/{id}/displays/{index}/layout",
            post(set_client_display_layout).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/clients/{id}/displays/{index}/command",
            post(set_client_display_command)
                .delete(clear_client_display_command)
                .layer(DefaultBodyLimit::max(MAX_CLIENT_COMMAND_PAYLOAD_BYTES)),
        )
        .route("/api/clients/search", get(search_connected_clients))
        .route("/api/refresh", get(get_refresh).post(bump_refresh))
        .route("/api/clear-cache", post(clear_cache))
        .route(
            "/api/log",
            post(player_log).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route("/api/ics-proxy", get(ics_proxy))
        // Phase 6 (0.1.12): the weather/traffic compatibility routes were removed; 410 names the add-on route.
        .route("/api/weather/lookup", get(legacy_route_gone))
        .route("/api/weather/forecast", get(legacy_route_gone))
        .route("/api/traffic/events", get(legacy_route_gone))
        .route("/api/traffic/map.png", get(legacy_route_gone))
        .route("/api/news/headlines", get(get_news_headlines))
        .route("/api/news/refresh", post(post_news_refresh))
        .route(
            "/api/templates",
            get(list_templates)
                .post(create_template)
                .layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .route(
            "/api/templates/{id}",
            get(get_template).patch(crate::page_templates::patch_template).delete(delete_template),
        )
        .route(
            "/api/display-overrides",
            get(get_overrides)
                .put(set_override)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/display-overrides/{display}",
            delete(clear_override),
        )
        .route("/api/files/{category}", get(list_files).post(upload_file).layer(DefaultBodyLimit::max(1024 * 1024 * 1024)))
        .route(
            "/api/files/{category}/{name}",
            delete(delete_file),
        )
        .route("/api/files/trash", get(list_trash))
        .route("/api/files/trash/{id}/restore", post(restore_trash))
        .route("/api/fonts/catalog", get(fonts_catalog_handler))
        .route("/api/fonts/preview-status", get(fonts_preview_status_handler))
        .route("/api/fonts/full-preview-css", get(fonts_full_preview_css_handler))
        .route("/api/fonts/installed", get(fonts_installed_handler))
        .route(
            "/api/fonts/download",
            post(fonts_download_handler).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/fonts/{filename}",
            delete(fonts_delete_handler),
        )
        .route(
            "/api/backups",
            get(backup_api::list_backups),
        )
        .route(
            "/api/backups",
            post(backup_api::create_backup),
        )
        .route(
            "/api/backups/software",
            get(backup_api::get_software_backup_settings)
                .post(backup_api::create_software_backup),
        )
        .route(
            "/api/backups/software/share",
            post(backup_api::save_software_backup_share)
                .delete(backup_api::clear_software_backup_share)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/backups/software/destination",
            post(backup_api::save_software_backup_destination)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/backups/{id}",
            delete(backup_api::delete_backup),
        )
        .route(
            "/api/backups/{id}",
            put(backup_api::restore_backup),
        )
        .route(
            "/api/backups/upload",
            put(backup_api::upload_backup),
        )
        .route(
            "/api/backups/download/{id}",
            get(backup_api::download_backup),
        )
        .route(
            "/api/schedules",
            get(list_schedules)
                .post(create_schedule)
                .layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/api/schedules/{id}",
            get(get_schedule)
                .put(update_schedule)
                .delete(delete_schedule)
                .layer(DefaultBodyLimit::max(256 * 1024)),
        )
        // ── Layout Sets ──────────────────────────────────────────
        .route(
            "/api/layout-sets",
            get(list_layout_sets)
                .post(create_layout_set)
                .layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/api/layout-sets/{id}",
            get(get_layout_set)
                .put(update_layout_set)
                .delete(delete_layout_set)
                .layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/api/layout-sets/{id}/entries",
            put(replace_layout_set_entries).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        // ── Widget Presets ──
        .route(
            "/api/widget-presets",
            get(list_widget_presets)
                .post(create_widget_preset)
                .layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route(
            "/api/widget-presets/{id}",
            get(get_widget_preset)
                .put(update_widget_preset)
                .delete(delete_widget_preset)
                .layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route(
            "/api/widget-presets/{id}/assets",
            post(add_widget_preset_asset).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/widget-presets/{id}/assets/{asset_id}",
            delete(remove_widget_preset_asset),
        )
        .route("/api/widget-presets/{id}/export", get(export_widget_preset))
        .route(
            "/api/widget-presets/import",
            post(import_widget_preset).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route(
            "/api/widget-presets/reset-defaults",
            post(reset_default_widget_presets),
        )
        // Version manager: the dashboard exposes GitHub Release Updates only.
        // Server installers still consume this signed static release asset.
        .route(
            "/install/screentra-cast-installers.tar.gz",
            get(download_screentra_cast_installers_handler),
        )
        .route("/api/version", get(get_version))
        // Interactive submissions — POST is unauthenticated (player-side data collection)
        .route(
            "/api/interactive/submit",
            post(post_interactive_submission_handler)
                .layer(DefaultBodyLimit::max(MAX_INTERACTIVE_BODY_BYTES as usize)),
        )
        .route(
            "/api/interactive/submissions",
            get(get_interactive_submissions_handler)
                .delete(delete_interactive_submissions_handler),
        )
        .route(
            "/api/interactive/submissions/stats",
            get(get_interactive_submissions_stats_handler),
        )
        .route(
            "/api/interactive/submissions/export.csv",
            get(export_interactive_submissions_csv_handler),
        )
        .route(
            "/api/interactive/submissions/sync-to-google",
            post(sync_interactive_submissions_to_google_handler)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/version/update/github",
            get(github_update_status_handler),
        )
        .route(
            "/api/version/update/github/check",
            post(github_update_check_handler),
        )
        .route(
            "/api/version/update/github/settings",
            post(github_update_settings_handler).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/version/update/apply",
            post(apply_github_update_handler),
        )
        .route(
            "/api/version/update/rollback",
            post(rollback_github_update_handler),
        )
        .route("/api/audit", get(list_audit_events_handler))
        .route("/api/me", get(get_me))
        .route(
            "/api/settings",
            get(crate::emergency_page::get_settings)
                .put(crate::emergency_page::put_settings)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/api/scope-catalog", get(get_scope_catalog))
        // System time
        .route("/api/system/time", get(get_system_time))
        .route(
            "/api/system/time/timezone",
            post(set_timezone).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/system/time/clock",
            post(set_clock).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/api/system/time/sync-ntp", post(sync_ntp))
        .route("/api/system/health", get(get_system_health))
        .route("/api/system/liveness", get(get_system_liveness))
        .route("/api/system/readiness", get(get_system_readiness))
        .route("/api/system/maintenance", get(get_maintenance_status))
        .route(
            "/api/system/maintenance/read-only",
            post(set_maintenance_read_only).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/system/prefetch-settings",
            get(get_prefetch_settings)
                .put(put_prefetch_settings)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/metrics", get(get_metrics))
        .route("/api/schedule-runs", get(list_schedule_runs))
        // User manager (admin-only handlers; still covered by global auth middleware)
        .nest(
            "/api/users",
            axum::Router::new()
                .route(
                    "/",
                    get(list_users)
                        .post(create_user)
                        .layer(DefaultBodyLimit::max(64 * 1024)),
                )
                .route(
                    "/{id}",
                    get(get_user)
                        .put(update_user)
                        .delete(delete_user)
                        .layer(DefaultBodyLimit::max(64 * 1024)),
                )
                .with_state(auth_app.clone()),
        )
        // Serve uploaded files (icons, images, videos, music, etc.)
        .route(
            "/api/setup",
            post(create_initial_admin)
                .layer(DefaultBodyLimit::max(64 * 1024))
                .with_state(auth_app.clone()),
        )
        .route(
            "/api/setup/",
            post(create_initial_admin)
                .layer(DefaultBodyLimit::max(64 * 1024))
                .with_state(auth_app.clone()),
        )
        .nest(
            "/api/setup",
            axum::Router::new()
                .route("/status", get(setup_status))
                .with_state(auth_app.clone()),
        )
        .nest(
            "/api/auth",
            axum::Router::new()
                .route(
                    "/login",
                    post(crate::auth::login).layer(DefaultBodyLimit::max(16 * 1024)),
                )
                .route(
                    "/step-up",
                    post(crate::auth::step_up).layer(DefaultBodyLimit::max(16 * 1024)),
                )
                .route("/step-up/clear", post(crate::auth::clear_step_up))
                .route("/logout", post(crate::auth::logout))
                .route("/status", get(crate::auth::status))
                .route(
                    "/google/login-url",
                    get(crate::auth::google_login_url),
                )
                .route(
                    "/google/callback",
                    get(crate::auth::google_callback),
                )
                .with_state(auth_app.clone()),
        )
        .nest(
            "/api/account",
            axum::Router::new()
                .route("/", get(crate::auth::account_status))
                .route(
                    "/password",
                    post(crate::auth::change_password)
                        .layer(DefaultBodyLimit::max(16 * 1024)),
                )
                .route("/google/bind-url", get(crate::auth::google_bind_url))
                .route("/google/unbind", post(crate::auth::google_unbind))
                .with_state(auth_app.clone()),
        )
        .nest(
            "/api/system/maintenance",
            axum::Router::new()
                .route("/purge-sessions", post(purge_sessions))
                .with_state(auth_app.clone()),
        )
        .route(
            "/clients/{client_id}/screenshot",
            get(crate::screenshot::get_screenshot)
                .post(crate::screenshot::post_screenshot)
                .layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route(
            "/api/screenshots",
            get(crate::screenshot::list_screenshots),
        )
        // E-sign bridge (screentra.esign-bridge package): a separate e-sign server (src/esign_bridge).
        .merge(crate::esign_bridge::api::router())
        .merge(crate::hall_pass::api::router())
        .merge(crate::google_directory::router())
        .merge(crate::printing::router())
        .merge(crate::page_templates::router())
        .layer(axum::middleware::from_fn_with_state(
            rate_limit_state,
            crate::api::rate_limit_files_layer,
        ))
        .layer(axum::middleware::from_fn_with_state(
            runtime_state.client_repository(),
            crate::scope::scope_guard,
        ))
        .layer(axum::middleware::from_fn_with_state(
            auth.clone(),
            crate::middleware::require_auth,
        ))
        .layer(axum::middleware::from_fn(
            crate::maintenance::maintenance_guard,
        ))
        .layer(axum::Extension(auth.clone()))
        // Live player boot: GET is the static page; POST carries the player capability in the form body so it
        // never appears in the page URL (see player_boot.rs).  Open like the static page.
        .route(
            "/player.html",
            axum::routing::post(crate::player_boot::player_boot_handler)
                .fallback_service(tower_http::services::ServeFile::new(crate::player_boot::PLAYER_HTML_PATH)),
        )
        .route("/install/player-client.sh", get(crate::client_updates::serve_player_client))
        .route("/install/player-client.sh.sig", get(crate::client_updates::serve_player_client_sig))
        .route("/install/releases/{id}/player-client.sh", get(crate::client_updates::serve_release_artifact))
        .route("/install/releases/{id}/player-client.sh.sig", get(crate::client_updates::serve_release_signature))
        .route("/uploads", get(serve_upload))
        .route("/uploads/{*path}", get(serve_upload))
        .route("/media/by-hash/{sha256}", get(serve_media_by_hash))
        // Content-addressed, verified widget files (Phase 2a).  Open like static assets
        // (a null-origin iframe carries no credentials); 404 unless the runtime is enabled.
        .route(
            "/addon-assets/{id}/{digest}/{*path}",
            get(crate::addon_runtime::http::asset_handler),
        )
        .fallback_service(static_files_service())
        // Cover the open player boot, upload, and static routes that are registered after require_auth.
        .layer(axum::middleware::from_fn(
            crate::maintenance::maintenance_guard,
        ))
        .layer(axum::middleware::from_fn(crate::api::csp_layer))
        .layer(axum::middleware::from_fn_with_state(
            metrics,
            crate::observability::request_layer,
        ))
        .layer(axum::middleware::from_fn(restore_host_header))
        .with_state(runtime_state)
}

/// The `static/` tree: gzip for text-like files when the client asks for it, and `Cache-Control: no-cache` so browsers
/// keep their copy but revalidate it (ServeDir answers `If-Modified-Since` with 304). File names are not fingerprinted,
/// so a long max-age would keep old UI code after an update. Already-compressed and binary files (archives, PDFs,
/// fonts, media) are sent as they are. `/install/` is never compressed: installers and their detached signatures are
/// fetched by scripts and players that verify the exact bytes, and byte ranges must keep working for big downloads.
fn static_files_service() -> axum::Router {
    use tower_http::compression::predicate::{NotForContentType, Predicate, SizeAbove};
    let no_cache = || {
        tower_http::set_header::SetResponseHeaderLayer::if_not_present(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-cache"),
        )
    };
    let compress_when = SizeAbove::new(1024)
        .and(NotForContentType::IMAGES)
        .and(NotForContentType::const_new("application/gzip"))
        .and(NotForContentType::const_new("application/x-gzip"))
        .and(NotForContentType::const_new("application/zip"))
        .and(NotForContentType::const_new("application/octet-stream"))
        .and(NotForContentType::const_new("application/pdf"))
        .and(NotForContentType::const_new("application/wasm"))
        .and(NotForContentType::const_new("font/"))
        .and(NotForContentType::const_new("video/"))
        .and(NotForContentType::const_new("audio/"));
    let site = tower::ServiceBuilder::new()
        .layer(no_cache())
        .layer(tower_http::compression::CompressionLayer::new().gzip(true).compress_when(compress_when))
        .service(tower_http::services::ServeDir::new("static").append_index_html_on_directories(true));
    let install = tower::ServiceBuilder::new()
        .layer(no_cache())
        .service(tower_http::services::ServeDir::new("static/install"));
    axum::Router::new().nest_service("/install", install).fallback_service(site)
}

#[cfg(test)]
mod static_files_tests {
    use super::static_files_service;
    use axum::body::{to_bytes, Body};
    use axum::http::{header, Request, StatusCode};
    use tower::ServiceExt;

    async fn get(path: &str, headers: &[(header::HeaderName, &str)]) -> axum::response::Response {
        let mut req = Request::builder().uri(path);
        for (k, v) in headers {
            req = req.header(k, *v);
        }
        static_files_service().oneshot(req.body(Body::empty()).unwrap()).await.unwrap()
    }

    #[tokio::test]
    async fn ui_files_are_gzipped_on_request_and_revalidated() {
        let r = get("/js/app.js", &[(header::ACCEPT_ENCODING, "gzip")]).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CONTENT_ENCODING], "gzip");
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-cache");
        let last_modified = r.headers()[header::LAST_MODIFIED].to_str().unwrap().to_string();
        let gz = to_bytes(r.into_body(), usize::MAX).await.unwrap();
        let mut plain = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&gz[..]), &mut plain).unwrap();
        assert_eq!(plain, std::fs::read("static/js/app.js").unwrap());
        assert!(gz.len() < plain.len() / 2);

        let identity = get("/js/app.js", &[]).await;
        assert!(identity.headers().get(header::CONTENT_ENCODING).is_none());
        let not_modified = get("/js/app.js", &[(header::IF_MODIFIED_SINCE, &last_modified)]).await;
        assert_eq!(not_modified.status(), StatusCode::NOT_MODIFIED);
        let index = get("/", &[(header::ACCEPT_ENCODING, "gzip")]).await;
        assert_eq!(index.status(), StatusCode::OK);
        assert_eq!(index.headers()[header::CACHE_CONTROL], "no-cache");
    }

    #[tokio::test]
    async fn installers_and_signatures_are_served_byte_for_byte() {
        // The stamped player installer, its signature and the player bundle are build outputs
        // (tools/stamp-player-installer.py; CI generates them before this test). Committed installers always exist.
        let committed = ["/install/player-client-bundle-install.sh", "/install/screentra-cast-server-install.sh", "/install/screentra-cast-client-update.pub"];
        let generated = ["/install/player-client.sh", "/install/player-client.sh.sig", "/install/player-client-bundle.tar.gz"];
        let present = generated.into_iter().filter(|path| std::path::Path::new(&format!("static{path}")).is_file());
        for path in committed.into_iter().chain(present) {
            let r = get(path, &[(header::ACCEPT_ENCODING, "gzip, br")]).await;
            assert_eq!(r.status(), StatusCode::OK, "{path}");
            assert!(r.headers().get(header::CONTENT_ENCODING).is_none(), "{path} must not be compressed");
            assert_eq!(r.headers()[header::CACHE_CONTROL], "no-cache");
            let body = to_bytes(r.into_body(), usize::MAX).await.unwrap();
            assert_eq!(&body[..], &std::fs::read(format!("static{path}")).unwrap()[..], "{path}");
        }
        let ranged = get("/install/player-client-bundle-install.sh", &[(header::RANGE, "bytes=0-9"), (header::ACCEPT_ENCODING, "gzip")]).await;
        assert_eq!(ranged.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(to_bytes(ranged.into_body(), usize::MAX).await.unwrap().len(), 10);
    }
}

/// HTTP/2 carries the host in the `:authority` pseudo-header (the request URI), not in a `Host` header.  The CSRF
/// check, login check and public URL code read `Host`, so over HTTPS (where browsers negotiate h2) every
/// cookie-authenticated save/publish failed with "CSRF origin required".  Restore `Host` from the URI authority when
/// it is missing; a client-sent `Host` is never replaced.
async fn restore_host_header(mut req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    add_missing_host_header(&mut req);
    next.run(req).await
}

fn add_missing_host_header<B>(req: &mut axum::http::Request<B>) {
    if req.headers().contains_key(axum::http::header::HOST) {
        return;
    }
    let authority = req.uri().authority().map(|a| a.as_str().to_string());
    if let Some(value) = authority.and_then(|a| axum::http::HeaderValue::from_str(&a).ok()) {
        req.headers_mut().insert(axum::http::header::HOST, value);
    }
}

#[cfg(test)]
mod host_header_tests {
    use super::add_missing_host_header;

    #[test]
    fn http2_authority_becomes_host_and_existing_host_is_kept() {
        let mut h2 = axum::http::Request::builder().uri("https://11.1.1.26:3000/api/layouts").body(()).unwrap();
        add_missing_host_header(&mut h2);
        assert_eq!(h2.headers()["host"], "11.1.1.26:3000");
        let mut h1 = axum::http::Request::builder().uri("https://evil.example/x").header("host", "11.1.1.26:3000").body(()).unwrap();
        add_missing_host_header(&mut h1);
        assert_eq!(h1.headers()["host"], "11.1.1.26:3000");
        let mut bare = axum::http::Request::builder().uri("/x").body(()).unwrap();
        add_missing_host_header(&mut bare);
        assert!(bare.headers().get("host").is_none());
    }
}

// ── Layout handlers ──────────────────────────────────────────

async fn list_layout_folders(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
) -> Result<AxumJson<Vec<LayoutFolder>>, (StatusCode, String)> {
    let folders = repository
        .list_layout_folders()
        .await
        .map_err(|_| internal_server_error())?;
    let filter = crate::scope::filter_from_principal(
        &repository,
        principal.as_ref().map(|Extension(p)| p),
    )
    .await?;
    if filter.is_unrestricted() {
        return Ok(AxumJson(folders));
    }
    Ok(AxumJson(
        folders
            .into_iter()
            .filter(|folder| filter.allows_folder(&folder.id))
            .collect(),
    ))
}

fn validate_layout_folder(folder: &LayoutFolder) -> Result<(), (StatusCode, String)> {
    if folder.id.trim().is_empty()
        || folder.id.len() > 128
        || folder.name.trim().is_empty()
        || folder.name.len() > 256
        || folder.parent_id.as_deref().is_some_and(|parent| parent.len() > 128)
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid layout folder".to_string()));
    }
    Ok(())
}

fn validate_layout_folder_id(id: &str) -> Result<(), (StatusCode, String)> {
    if id.trim().is_empty() || id.len() > 128 {
        return Err((StatusCode::BAD_REQUEST, "Invalid layout folder identifier".to_string()));
    }
    Ok(())
}

async fn create_layout_folder(
    State(repository): State<ClientRepository>,
    AxumJson(mut folder): AxumJson<LayoutFolder>,
) -> Result<AxumJson<LayoutFolder>, (StatusCode, String)> {
    if folder.id.is_empty() {
        folder.id = Uuid::new_v4().to_string();
    }
    let now = Utc::now().to_rfc3339();
    folder.created_at = now.clone();
    folder.updated_at = now;
    folder.name = folder.name.trim().to_string();
    validate_layout_folder(&folder)?;
    repository
        .save_layout_folder(&folder)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(folder))
}

async fn update_layout_folder(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    AxumJson(mut folder): AxumJson<LayoutFolder>,
) -> Result<AxumJson<LayoutFolder>, (StatusCode, String)> {
    validate_layout_folder_id(&id)?;
    let existing = repository
        .get_layout_folder(&id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "Folder not found".to_string()))?;
    folder.id = id;
    folder.created_at = existing.created_at;
    folder.updated_at = Utc::now().to_rfc3339();
    folder.name = folder.name.trim().to_string();
    validate_layout_folder(&folder)?;
    repository
        .save_layout_folder(&folder)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(folder))
}

async fn delete_layout_folder(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    validate_layout_folder_id(&id)?;
    repository
        .delete_layout_folder(&id)
        .await
        .map_err(|_| (StatusCode::CONFLICT, "Layout folder cannot be deleted".to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Default, Deserialize)]
struct ListLayoutsQuery {
    #[serde(default)]
    include_labels: Option<String>,
}

fn include_labels_requested(query: &ListLayoutsQuery) -> bool {
    matches!(
        query
            .include_labels
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("1" | "true" | "yes")
    )
}

fn layout_kind_is_label(kind: &str) -> bool {
    kind.eq_ignore_ascii_case("label")
}

async fn reject_label_layout_id(
    repository: &ClientRepository,
    layout_id: Option<&str>,
) -> Result<(), (StatusCode, String)> {
    let Some(id) = layout_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(());
    };
    match repository.get_layout(id).await {
        Ok(Some(layout)) if layout_kind_is_label(&layout.kind) => Err((
            StatusCode::BAD_REQUEST,
            "Label templates cannot be assigned to displays or schedules".to_string(),
        )),
        Ok(_) => Ok(()),
        Err(_) => Err(internal_server_error()),
    }
}

async fn reject_label_layout_ids(
    repository: &ClientRepository,
    ids: &[String],
) -> Result<(), (StatusCode, String)> {
    for id in ids {
        reject_label_layout_id(repository, Some(id)).await?;
    }
    Ok(())
}

fn layout_item_ids(items: &[crate::models::SetScheduleItem]) -> Vec<String> {
    items.iter().map(|item| item.layout_id.clone()).collect()
}

fn layout_set_item_ids(items: &[crate::models::LayoutSetEntry]) -> Vec<String> {
    items.iter().map(|item| item.layout_id.clone()).collect()
}

async fn list_layouts(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    Query(query): Query<ListLayoutsQuery>,
) -> Result<AxumJson<Vec<Layout>>, (StatusCode, String)> {
    let include_labels = include_labels_requested(&query);
    let filter = crate::scope::filter_from_principal(
        &repository,
        principal.as_ref().map(|Extension(p)| p),
    )
    .await?;
    let mut layouts = Vec::new();
    for mut layout in repository
        .list_layouts()
        .await
        .map_err(|_| internal_server_error())?
    {
        if !include_labels && layout_kind_is_label(&layout.kind) {
            continue;
        }
        let created_by = repository
            .postgres_store()
            .get_layout_created_by(&layout.id)
            .await
            .map_err(|_| internal_server_error())?;
        if filter.allows_layout(&layout.id, layout.folder_id.as_deref(), created_by.as_deref()) {
            redact_calendar_sources(&mut layout);
            crate::camera_rtsp::redact_public(&mut layout);
            layouts.push(layout);
        }
    }
    Ok(AxumJson(layouts))
}

async fn get_layout(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<AxumJson<Layout>, (StatusCode, String)> {
    validate_optional_layout_id(Some(&id))?;
    let mut layout = repository
        .get_layout(&id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "Layout not found".to_string()))?;
    redact_calendar_sources(&mut layout);
    crate::camera_rtsp::redact_public(&mut layout);
    Ok(AxumJson(layout))
}

async fn get_edit_layout(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    Path(id): Path<String>,
) -> Result<AxumJson<Layout>, (StatusCode, String)> {
    validate_optional_layout_id(Some(&id))?;
    crate::scope::require_layout_in_scope(
        &repository,
        principal.as_ref().map(|Extension(p)| p),
        &id,
    )
    .await?;
    let mut layout = repository
        .get_layout(&id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "Layout not found".to_string()))?;
    crate::camera_rtsp::annotate_editor_secrets(&repository, &mut layout)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(layout))
}

const MAX_LAYOUT_WIDGETS: usize = 4_096;
const MAX_LAYOUT_ITEMS: usize = 256;
const MAX_WIDGET_PROPS_BYTES: usize = 256 * 1024;

fn validate_layout_payload(layout: &Layout) -> Result<(), (StatusCode, String)> {
    reject_legacy_camera_urls(layout)?;
    crate::camera_rtsp::validate_layout_rtsp(layout).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    if layout.id.trim().is_empty()
        || layout.id.len() > 256
        || layout.name.trim().is_empty()
        || layout.name.len() > 256
        || layout.folder_id.as_deref().is_some_and(|folder| folder.len() > 128)
        || !matches!(layout.page_type.as_str(), "single" | "interactive" | "set")
        || !matches!(layout.timing_mode.as_str(), "global" | "per_layout")
        || !matches!(layout.canvas_orientation.as_str(), "landscape" | "portrait")
        || layout.widgets.len() > MAX_LAYOUT_WIDGETS
        || layout.items.len() > MAX_LAYOUT_ITEMS
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid layout".to_string()));
    }
    for (index, widget) in layout.widgets.iter().enumerate() {
        if widget.id.trim().is_empty() || widget.id.len() > 128 {
            return Err((StatusCode::BAD_REQUEST, "Invalid layout widget".to_string()));
        }
        if layout.widgets[..index].iter().any(|other| other.id == widget.id) {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "Layout widgets must have unique ids".to_string(),
            ));
        }
        let props_bytes = serde_json::to_vec(&widget.props)
            .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid layout widget".to_string()))?;
        if props_bytes.len() > MAX_WIDGET_PROPS_BYTES {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "Layout widget properties are too large".to_string()));
        }
        let wire = serde_json::to_value(&widget.widget_type)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        if let Err(message) = crate::code_symbol::validate_code_props(&wire, &widget.props, None) {
            return Err((StatusCode::BAD_REQUEST, message));
        }
    }
    for item in &layout.items {
        if item.layout_id.trim().is_empty()
            || item.layout_id.len() > 256
            || item.duration.is_some_and(|duration| duration <= 0 || duration > 86_400)
        {
            return Err((StatusCode::BAD_REQUEST, "Invalid layout set item".to_string()));
        }
    }
    Ok(())
}

fn bad_request(message: impl Into<String>) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, message.into())
}

fn normalize_layout_expiry(layout: &mut Layout) -> Result<(), (StatusCode, String)> {
    let (publish_at, expires_at) = crate::content_expiry::normalize_window(
        layout.publish_at.as_deref(),
        layout.expires_at.as_deref(),
    )
    .map_err(bad_request)?;
    layout.publish_at = publish_at;
    layout.expires_at = expires_at;
    Ok(())
}

fn normalize_entry_expiry(
    publish_at: Option<&str>,
    expires_at: Option<&str>,
) -> Result<(Option<String>, Option<String>), StatusCode> {
    crate::content_expiry::normalize_window(publish_at, expires_at).map_err(|_| StatusCode::BAD_REQUEST)
}

struct ResolvedPlayerContent {
    layout_id: Option<String>,
    layout: Option<Layout>,
    layout_set: Option<LayoutSetWithItems>,
    next_change_at: Option<String>,
}

async fn load_layout_for_player(
    repository: &ClientRepository,
    layout_id: &str,
    prefer_published: bool,
) -> Result<Option<Layout>, String> {
    if prefer_published {
        if let Some(layout) = repository.get_published_layout(layout_id).await? {
            return Ok(Some(layout));
        }
    }
    repository.get_layout(layout_id).await
}

async fn resolve_player_content(
    repository: &ClientRepository,
    client_id: &str,
    display_index: Option<i64>,
    prefer_published: bool,
) -> Result<ResolvedPlayerContent, String> {
    let now = Utc::now();
    let assigned = if let Some(index) = display_index {
        repository.get_display_config(client_id, index).await?.0
    } else {
        repository.get_client_assignment(client_id).await?
    };
    let default_layout = repository.get_client_assignment(client_id).await?;
    let scheduled = if let Some(index) = display_index {
        crate::schedule::scheduled_layout_for_display(
            repository,
            client_id,
            index,
            chrono::Local::now(),
        )
        .await?
    } else {
        crate::schedule::scheduled_layout_for_display(repository, client_id, 0, chrono::Local::now())
            .await?
    };

    let mut layouts = std::collections::HashMap::<String, Layout>::new();
    for candidate in [&assigned, &scheduled, &default_layout] {
        if let Some(id) = candidate.as_deref().filter(|id| !id.is_empty()) {
            if !layouts.contains_key(id) {
                if let Some(layout) = repository.get_layout(id).await? {
                    layouts.insert(id.to_string(), layout);
                }
            }
        }
    }

    let layout_id = crate::content_expiry::first_active_layout_id(
        &[assigned.clone(), scheduled.clone(), default_layout.clone()],
        |id| {
            layouts
                .get(id)
                .is_some_and(|layout| crate::content_expiry::layout_is_active(layout, now))
        },
    );

    let mut unfiltered_set = None;
    if let Some(id) = assigned.as_deref().or(layout_id.as_deref()) {
        let sets = repository.get_layout_sets_for_layouts(&[id.to_string()]).await?;
        unfiltered_set = sets.get(id).cloned();
        if let Some(set) = unfiltered_set.as_ref() {
            for entry in &set.items {
                if !layouts.contains_key(&entry.layout_id) {
                    if let Some(layout) = repository.get_layout(&entry.layout_id).await? {
                        layouts.insert(entry.layout_id.clone(), layout);
                    }
                }
            }
        }
    }

    let layout = if let Some(ref id) = layout_id {
        load_layout_for_player(repository, id, prefer_published).await?
    } else {
        None
    };

    let layout_set = if let Some(set) = unfiltered_set.as_ref() {
        let filtered = crate::content_expiry::filter_active_set_entries(
            set,
            |entry_layout_id| {
                layouts.get(entry_layout_id).is_some_and(|layout| {
                    crate::content_expiry::layout_is_active(layout, now)
                })
            },
            now,
        );
        if filtered.items.is_empty() {
            None
        } else {
            Some(filtered)
        }
    } else {
        None
    };

    let mut next_layouts: Vec<&Layout> = layouts.values().collect();
    if let Some(layout) = layout.as_ref() {
        next_layouts.push(layout);
    }
    let next_change_at = crate::content_expiry::collect_next_changes(
        &next_layouts,
        unfiltered_set.as_ref(),
        now,
    )
    .map(crate::content_expiry::format_utc);

    Ok(ResolvedPlayerContent {
        layout_id,
        layout,
        layout_set,
        next_change_at,
    })
}

fn insert_next_change_at(payload: &mut serde_json::Value, next_change_at: Option<String>) {
    if let (Some(object), Some(next)) = (payload.as_object_mut(), next_change_at) {
        object.insert("next_change_at".to_string(), serde_json::Value::String(next));
    }
}

async fn insert_watchdog_config_hints(
    repository: &ClientRepository,
    client_id: &str,
    display_index: i64,
    resolved: &ResolvedPlayerContent,
    prefer_published: bool,
    payload: &mut serde_json::Value,
) -> Result<(), String> {
    let watchdog_static = repository
        .get_display_watchdog_static(client_id, display_index)
        .await?;
    let mut member_layouts = Vec::new();
    if let Some(set) = resolved.layout_set.as_ref() {
        if set.items.len() == 1 {
            if let Some(layout) =
                load_layout_for_player(repository, &set.items[0].layout_id, prefer_published).await?
            {
                member_layouts.push(layout);
            }
        }
    }
    let dynamic = crate::display_watchdog::player_content_is_dynamic(
        resolved.layout.as_ref(),
        resolved.layout_set.as_ref(),
        &member_layouts,
    );
    if let Some(object) = payload.as_object_mut() {
        object.insert("dynamic".to_string(), serde_json::Value::Bool(dynamic));
        object.insert(
            "watchdog_static".to_string(),
            serde_json::Value::Bool(watchdog_static),
        );
    }
    Ok(())
}

async fn create_layout(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    AxumJson(mut layout): AxumJson<Layout>,
) -> Result<AxumJson<Layout>, (StatusCode, String)> {
    if layout.id.is_empty() {
        layout.id = Uuid::new_v4().to_string();
    }
    validate_optional_layout_id(Some(&layout.id))?;
    let now = Utc::now().to_rfc3339();
    if layout.page_type.is_empty() {
        layout.page_type = "single".to_string();
    }
    if layout.timing_mode.is_empty() {
        layout.timing_mode = "global".to_string();
    }
    if layout.duration < 1 {
        layout.duration = 15;
    }
    if layout.kind.trim().is_empty() {
        layout.kind = if layout.interactive { "interactive".into() } else { "signage".into() };
    }
    if layout.created_at.is_empty() {
        layout.created_at = now.clone();
    }
    layout.updated_at = now;
    crate::layout_normalize::normalize_layout(&mut layout);
    normalize_layout_expiry(&mut layout)?;
    validate_layout_payload(&layout)?;
    crate::show_on_trigger::stamp_immediate_durations(&mut layout, None);
    crate::show_on_trigger::validate_layout_triggers(&layout).map_err(bad_request)?;
    crate::show_on_trigger::preserve_data_triggers_without_access(
        &mut layout,
        None,
        principal.as_ref().map(|Extension(p)| p.role.as_str()),
    )
    .map_err(|message| (StatusCode::FORBIDDEN, message))?;
    reject_label_layout_ids(&repository, &layout_item_ids(&layout.items)).await?;
    crate::camera_rtsp::prepare_layout_for_save(&repository, &mut layout)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    if let Some(Extension(principal)) = principal.as_ref() {
        let filter = crate::scope::load_filter(&repository, principal)
            .await
            .map_err(|_| internal_server_error())?;
        if !filter.is_unrestricted() {
            if let Some(folder_id) = layout.folder_id.as_deref() {
                if !filter.allows_folder(folder_id) {
                    return Err(crate::scope::deny_out_of_scope());
                }
            }
        }
    }
    repository
        .save_layout(&layout)
        .await
        .map_err(|_| internal_server_error())?;
    crate::camera_rtsp::annotate_editor_secrets(&repository, &mut layout)
        .await
        .map_err(|_| internal_server_error())?;
    if let Some(Extension(principal)) = principal.as_ref() {
        repository
            .postgres_store()
            .set_layout_created_by_if_empty(&layout.id, &principal.username)
            .await
            .map_err(|_| internal_server_error())?;
    }
    if let Err(error) = crate::interactive_data::sync_layout_bindings(&repository, &layout).await {
        log::warn!("could not index data field bindings for layout {}: {error}", layout.id);
    }
    // If the layout contains any News widgets, make sure their feed URLs
    // are registered in the news_feeds cache so the next maintenance pass
    // starts fetching them. Errors here are non-fatal: the maintenance
    // loop will just not have anything to fetch until the user adds a
    // feed URL.
    for (_, url) in crate::news::collect_news_feed_urls(&[layout.clone()]) {
        if let Err(e) = repository.ensure_news_feed_registered(&url).await {
            log::warn!("could not register news feed {url}: {e}");
        }
    }
    Ok(AxumJson(layout))
}

async fn update_layout(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<AxumJson<Layout>, (StatusCode, String)> {
    validate_optional_layout_id(Some(&id))?;
    crate::scope::require_layout_in_scope(
        &repository,
        principal.as_ref().map(|Extension(p)| p),
        &id,
    )
    .await?;
    let raw: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid layout".to_string()))?;
    let mut layout: Layout = serde_json::from_value(raw.clone())
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid layout".to_string()))?;
    let existing = repository
        .get_layout(&id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "Layout not found".to_string()))?;
    layout.id = id;
    if raw.get("publish_at").is_none() {
        layout.publish_at = existing.publish_at.clone();
    }
    if raw.get("expires_at").is_none() {
        layout.expires_at = existing.expires_at.clone();
    }
    preserve_calendar_sources(&existing, &mut layout);
    if layout.page_type.is_empty() {
        layout.page_type = "single".to_string();
    }
    if layout.timing_mode.is_empty() {
        layout.timing_mode = "global".to_string();
    }
    if layout.duration < 1 {
        layout.duration = 15;
    }
    if layout.kind.trim().is_empty() {
        layout.kind = if existing.kind.trim().is_empty() {
            if layout.interactive { "interactive".into() } else { "signage".into() }
        } else {
            existing.kind.clone()
        };
    }
    layout.updated_at = Utc::now().to_rfc3339();
    crate::layout_normalize::normalize_layout(&mut layout);
    normalize_layout_expiry(&mut layout)?;
    validate_layout_payload(&layout)?;
    crate::show_on_trigger::stamp_immediate_durations(&mut layout, Some(&existing));
    crate::show_on_trigger::validate_layout_triggers(&layout).map_err(bad_request)?;
    crate::show_on_trigger::preserve_data_triggers_without_access(
        &mut layout,
        Some(&existing),
        principal.as_ref().map(|Extension(p)| p.role.as_str()),
    )
    .map_err(|message| (StatusCode::FORBIDDEN, message))?;
    reject_label_layout_ids(&repository, &layout_item_ids(&layout.items)).await?;
    crate::camera_rtsp::prepare_layout_for_save(&repository, &mut layout)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    repository
        .save_layout(&layout)
        .await
        .map_err(|_| internal_server_error())?;
    crate::pg_notify::invalidate_layout(&layout.id).await;
    if let Err(error) = crate::interactive_data::sync_layout_bindings(&repository, &layout).await {
        log::warn!("could not index data field bindings for layout {}: {error}", layout.id);
    }
    for (_, url) in crate::news::collect_news_feed_urls(&[layout.clone()]) {
        if let Err(e) = repository.ensure_news_feed_registered(&url).await {
            log::warn!("could not register news feed {url}: {e}");
        }
    }
    crate::camera_rtsp::annotate_editor_secrets(&repository, &mut layout)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(layout))
}

async fn list_layout_revisions(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<AxumJson<Vec<crate::models::LayoutRevision>>, (StatusCode, String)> {
    validate_optional_layout_id(Some(&id))?;
    let revisions = repository
        .list_layout_revisions(&id)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(revisions))
}

#[derive(Debug, Default, Deserialize)]
struct PublishLayoutPayload {
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    request_approval: bool,
}

fn publish_payload(body: &[u8]) -> Result<(Option<String>, bool), (StatusCode, String)> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok((None, false));
    }
    let payload: PublishLayoutPayload = serde_json::from_slice(body)
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid publish request".to_string()))?;
    let note = payload.note.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    if note.as_ref().is_some_and(|n| n.len() > 500 || n.chars().any(|c| c.is_control())) {
        return Err((StatusCode::BAD_REQUEST, "Publish note must be 1-500 printable characters".to_string()));
    }
    Ok((note, payload.request_approval))
}

async fn publish_layout(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<Response, (StatusCode, String)> {
    validate_optional_layout_id(Some(&id))?;
    crate::scope::require_layout_in_scope(
        &repository,
        principal.as_ref().map(|Extension(p)| p),
        &id,
    )
    .await?;
    let (note, request_approval) = publish_payload(&body)?;
    let layout = repository
        .get_layout(&id)
        .await
        .map_err(|_| internal_server_error())?;
    let Some(mut layout) = layout else {
        return Err((StatusCode::NOT_FOUND, "Layout not found".to_string()));
    };
    if let Err(error) = crate::interactive_data::display::validate_publish(&repository, &layout, principal.as_ref().map(|p| p.0.role.as_str())).await {
        return Ok(error.into_response());
    }
    if let Err(error) = crate::interactive_data::lookup::validate_publish(&repository, &layout, principal.as_ref().map(|p| p.0.role.as_str())).await {
        return Ok(error.into_response());
    }
    if crate::show_on_trigger::layout_uses_data_tables(&layout)
        && !principal.as_ref().is_some_and(|Extension(p)| crate::middleware::role_has_capability(&p.role, "data_view"))
    {
        return Err((StatusCode::FORBIDDEN, "Publishing data-table Show on Trigger conditions requires permission to view data tables".into()));
    }
    let warnings = match crate::interactive_data::attach_data_capture(&repository, &mut layout).await {
        Ok(warnings) => warnings,
        Err(error) => return Ok(error.into_response()),
    };
    let principal_ref = principal.as_ref().map(|Extension(p)| p);
    let role = principal_ref.map(|p| p.role.as_str()).unwrap_or("admin");
    let required = crate::layout_approvals::approval_required_for_layout(&repository, &layout)
        .await
        .map_err(|_| internal_server_error())?;
    if crate::layout_approvals::should_queue_publish(role, required, request_approval) {
        return crate::layout_approvals::queue_publish(
            &repository,
            principal_ref,
            &layout,
            note.as_deref(),
        )
        .await;
    }
    let by = principal.map(|Extension(p)| p.username);
    let mut result = publish_snapshot(&repository, &id, &layout, by.as_deref(), note.as_deref(), None).await?;
    result["warnings"] = serde_json::json!(warnings);
    Ok(AxumJson(result).into_response())
}

#[derive(Debug, Deserialize)]
struct RollbackPayload {
    revision: i64,
    #[serde(default)]
    note: Option<String>,
}

/// Roll the live layout back by publishing an old snapshot again as a new
/// revision (history is never rewritten). The snapshot keeps its data pin.
async fn rollback_layout(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    Path(id): Path<String>,
    AxumJson(payload): AxumJson<RollbackPayload>,
) -> Result<Response, (StatusCode, String)> {
    validate_optional_layout_id(Some(&id))?;
    let (revision, snapshot) = crate::interactive_data::revision_snapshot(&repository, &id, Some(payload.revision))
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "Revision not found".to_string()))?;
    let layout: Layout = serde_json::from_value(snapshot).map_err(|_| internal_server_error())?;
    if let Err(error) = crate::interactive_data::display::validate_publish(&repository, &layout, principal.as_ref().map(|p| p.0.role.as_str())).await {
        return Ok(error.into_response());
    }
    if let Err(error) = crate::interactive_data::lookup::validate_publish(&repository, &layout, principal.as_ref().map(|p| p.0.role.as_str())).await {
        return Ok(error.into_response());
    }
    if crate::show_on_trigger::layout_uses_data_tables(&layout)
        && !principal.as_ref().is_some_and(|Extension(p)| crate::middleware::role_has_capability(&p.role, "data_view"))
    {
        return Err((StatusCode::FORBIDDEN, "Publishing data-table Show on Trigger conditions requires permission to view data tables".into()));
    }
    let note = payload
        .note
        .map(|n| n.trim().chars().take(500).collect::<String>())
        .filter(|n| !n.is_empty() && !n.chars().any(|c| c.is_control()))
        .unwrap_or_else(|| format!("Rolled back to revision {revision}"));
    let by = principal.map(|Extension(p)| p.username);
    let result = publish_snapshot(&repository, &id, &layout, by.as_deref(), Some(&note), Some(revision)).await?;
    Ok(AxumJson(result).into_response())
}

pub(crate) async fn publish_snapshot(
    repository: &ClientRepository,
    id: &str,
    layout: &Layout,
    published_by: Option<&str>,
    note: Option<&str>,
    restored_from: Option<i64>,
) -> Result<serde_json::Value, (StatusCode, String)> {
    let revision = repository
        .publish_layout_revision(layout, published_by)
        .await
        .map_err(|_| internal_server_error())?;
    if let Err(error) = crate::interactive_data::stamp_revision(repository, layout, revision.revision, note, restored_from).await {
        log::warn!("could not stamp layout revision {} of {}: {error}", revision.revision, id);
    }
    let epoch = repository
        .bump_refresh_epoch()
        .await
        .map_err(|_| internal_server_error())?;
    let mut reload_queued = 0usize;
    let reload_payload = serde_json::json!({
        "all_displays": true,
        "published_revision": revision.revision,
    });
    for client in repository
        .list_registered_clients()
        .await
        .map_err(|_| internal_server_error())?
    {
        let client_id = &client.0;
        let enrolled = client.14 != 0;
        let is_virtual = client.21 != 0;
        if !enrolled || is_virtual {
            continue;
        }
        let (_, client_layout_id, displays) = repository
            .list_client_displays(client_id)
            .await
            .map_err(|_| internal_server_error())?;
        let assigned = client_layout_id.as_deref() == Some(id)
            || displays
                .iter()
                .any(|display| display.assigned_layout_id.as_deref() == Some(id));
        if assigned {
            queue_repository_command(
                repository,
                client_id,
                "reload_layout",
                Some(&reload_payload),
                Some("system"),
                )
                .await
                .map_err(command_queue_http_error)?;
            reload_queued += 1;
        }
    }
    crate::pg_notify::invalidate_layout(id).await;
    log::info!("layout published layout_id={} revision={} refresh_epoch={} reload_queued={} restored_from={:?}", id, revision.revision, epoch, reload_queued, restored_from);
    Ok(serde_json::json!({
        "layout_id": id,
        "revision": revision.revision,
        "refresh_epoch": epoch,
        "reload_queued": reload_queued,
        "published_at": revision.created_at,
        "restored_from": restored_from,
        "data_capture": layout.data_capture.as_ref().map(|c| serde_json::json!({"table_id": c.get("table_id"), "schema_version": c.get("schema_version")})),
    }))
}

async fn delete_layout(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    validate_optional_layout_id(Some(&id))?;
    crate::scope::require_layout_in_scope(
        &repository,
        principal.as_ref().map(|Extension(p)| p),
        &id,
    )
    .await?;
    repository
        .delete_layout(&id)
        .await
        .map_err(|_| internal_server_error())?;
    let _ = crate::camera_rtsp::delete_layout_secrets(&repository, &id).await;
    crate::pg_notify::invalidate_layout(&id).await;
    Ok(StatusCode::NO_CONTENT)
}

// ── Display handlers ─────────────────────────────────────────

async fn list_displays(
    State(repository): State<ClientRepository>,
) -> Result<AxumJson<Vec<DisplayInfo>>, (StatusCode, String)> {
    let mut displays = detect_displays();
    let overrides = repository
        .get_display_overrides()
        .await
        .unwrap_or_default();
    for display in &mut displays {
        if let Some((w, h)) = overrides.get(&display.connector) {
            display.override_width = Some(*w);
            display.override_height = Some(*h);
            display.current_mode = Some(DisplayMode {
                width: *w,
                height: *h,
                refresh_rate: display
                    .current_mode
                    .as_ref()
                    .map(|m| m.refresh_rate)
                    .unwrap_or(60.0),
            });
            display.label = format!("{} ({}x{} overridden)", display.connector, w, h);
        }
    }
    Ok(AxumJson(displays))
}

// ── Display State handlers ───────────────────────────────────

async fn get_display_state(
    State(repository): State<ClientRepository>,
) -> Result<AxumJson<DisplayState>, (StatusCode, String)> {
    repository
        .get_display_state()
        .await
        .map(AxumJson)
        .map_err(|_| internal_server_error())
}

async fn get_display_state_for_display(
    State(repository): State<ClientRepository>,
    Path(display): Path<String>,
) -> Result<AxumJson<DisplayState>, (StatusCode, String)> {
    validate_display_identifier(&display).map_err(|status| (status, "invalid display identifier".to_string()))?;
    if let Some(assignment) = repository
        .get_display_assignment(&display)
        .await
        .map_err(|_| internal_server_error())?
    {
        Ok(AxumJson(DisplayState {
            assignments: vec![assignment],
        }))
    } else {
        Ok(AxumJson(DisplayState {
            assignments: vec![],
        }))
    }
}

const MAX_DISPLAY_STATE_ASSIGNMENTS: usize = 4096;
const MAX_DISPLAY_NAME_BYTES: usize = 256;

fn validate_display_identifier(display: &str) -> Result<(), StatusCode> {
    if display.trim().is_empty() || display.len() > MAX_DISPLAY_NAME_BYTES {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}

fn validate_display_state(state: &DisplayState) -> Result<(), StatusCode> {
    if state.assignments.len() > MAX_DISPLAY_STATE_ASSIGNMENTS {
        return Err(StatusCode::BAD_REQUEST);
    }
    if state.assignments.iter().any(|assignment| {
        assignment.display.trim().is_empty()
            || assignment.display.len() > MAX_DISPLAY_NAME_BYTES
            || assignment
                .layout_id
                .as_deref()
                .is_some_and(|layout_id| layout_id.len() > 128)
    }) {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}

async fn set_display_state(
    State(repository): State<ClientRepository>,
    AxumJson(state): AxumJson<DisplayState>,
) -> Result<AxumJson<DisplayState>, (StatusCode, String)> {
    validate_display_state(&state).map_err(|status| (status, "Invalid display state".to_string()))?;
    for assignment in &state.assignments {
        reject_label_layout_id(&repository, assignment.layout_id.as_deref()).await?;
        repository
            .set_display_assignment(&assignment.display, assignment.layout_id.as_deref())
            .await
            .map_err(|_| internal_server_error())?;
    }
    crate::pg_notify::invalidate_all().await;
    Ok(AxumJson(state))
}

/// DELETE /api/display-state/{display}
///
/// Remove a single display's assignment. Returns the number of rows
/// deleted (0 if the display had no assignment). Useful for cleaning
/// up orphaned state after a schedule is removed or a layout is
/// deleted.
async fn delete_display_state(
    State(repository): State<ClientRepository>,
    Path(display): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_display_identifier(&display)
        .map_err(|status| (status, "Invalid display identifier".to_string()))?;
    let rows = repository
        .delete_display_assignment(&display)
        .await
        .map_err(|_| internal_server_error())?;
    crate::pg_notify::invalidate_all().await;
    Ok(AxumJson(
        serde_json::json!({"deleted": rows, "display": display}),
    ))
}

// ── System Status handler ────────────────────────────────────

fn addon_error_response(error: AddonError) -> (StatusCode, String) {
    match error {
        AddonError::Invalid(message) => (StatusCode::BAD_REQUEST, message),
        AddonError::AlreadyInstalled => (StatusCode::CONFLICT, error.to_string()),
        AddonError::NotFound => (StatusCode::NOT_FOUND, error.to_string()),
        AddonError::Io(message) => {
            log::error!("Addon manager storage failure: {message}");
            internal_server_error()
        }
    }
}

fn require_addon_storage_admin(
    principal: &crate::middleware::AuthenticatedPrincipal,
) -> Result<(), (StatusCode, String)> {
    if principal.role == "admin" {
        Ok(())
    } else {
        Err((
            StatusCode::FORBIDDEN,
            "administrator role required".to_string(),
        ))
    }
}

async fn audit_trusted_service_stage_event(
    state: &RuntimeState,
    principal: &crate::middleware::AuthenticatedPrincipal,
    event_type: &str,
    target: &str,
    outcome: &str,
    detail: Option<&str>,
) -> Result<(), String> {
    state
        .client_repository()
        .record_audit_event(
            Some(&principal.username),
            Some(&principal.role),
            event_type,
            Some(target),
            outcome,
            detail,
            &Utc::now().to_rfc3339(),
        )
        .await
        .map(|_| ())
        .map_err(|error| {
            log::error!("trusted service audit persistence failed: {error}");
            "trusted service audit persistence failed".to_string()
        })
}

/// Best-effort audit for add-on state changes that already happened: a failed
/// audit write is logged but never turns a completed action into an error.
async fn audit_addon_event(
    state: &RuntimeState,
    principal: &crate::middleware::AuthenticatedPrincipal,
    event_type: &str,
    target: &str,
    outcome: &str,
    detail: &str,
) {
    if let Err(error) =
        audit_trusted_service_stage_event(state, principal, event_type, target, outcome, Some(detail)).await
    {
        log::error!("addon audit persistence failed for {event_type}: {error}");
    }
}

async fn get_addon_data_channel(
    Path((addon_id, channel)): Path<(String, String)>,
    axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
    headers: HeaderMap,
) -> Result<axum::response::Response, (StatusCode, String)> {
    // Add-on widget runtime (Phase 2a); `None` unless SCREENTRA_CAST_ADDON_WIDGETS is set.
    if let Some(response) =
        crate::addon_runtime::http::data_response(&addon_id, &channel, raw_query.as_deref(), &headers).await
    {
        return Ok(response);
    }
    crate::addons::validate_addon_storage_namespace(&addon_id)
        .and(crate::addons::validate_addon_storage_key(&channel))
        .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    match crate::widget_registry::find_data_channel(&addon_id, &channel) {
        // No provider is wired up yet; the registry is empty.
        Some(_) | None => Err((
            StatusCode::NOT_FOUND,
            "Addon data channel not found".to_string(),
        )),
    }
}

async fn get_addon_storage(
    State(repository): State<AddonStorageRepository>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path((addon_id, storage_key)): Path<(String, String)>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    crate::addons::validate_addon_storage_namespace(&addon_id)
        .and(crate::addons::validate_addon_storage_key(&storage_key))
        .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    let value_json = repository
        .get(&addon_id, &storage_key)
        .await
        .map_err(|error| {
            log::error!("addon storage read failed: {error}");
            internal_server_error()
        })?
        .ok_or((StatusCode::NOT_FOUND, "Addon storage entry not found".to_string()))?;
    let value = serde_json::from_str(&value_json).map_err(|error| {
        log::error!("addon storage contains invalid JSON: {error}");
        internal_server_error()
    })?;
    Ok(AxumJson(value))
}

async fn set_addon_storage(
    State(repository): State<AddonStorageRepository>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path((addon_id, storage_key)): Path<(String, String)>,
    AxumJson(value): AxumJson<serde_json::Value>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    crate::addons::validate_addon_storage_namespace(&addon_id)
        .and(crate::addons::validate_addon_storage_key(&storage_key))
        .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    let value_json = serde_json::to_string(&value).map_err(|_| internal_server_error())?;
    crate::addons::validate_addon_storage_value(&value_json)
        .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    repository
        .set(&addon_id, &storage_key, &value_json, &Utc::now().to_rfc3339())
        .await
        .map_err(|error| {
            log::error!("addon storage write failed: {error}");
            internal_server_error()
        })?;
    crate::pg_notify::invalidate_addon(&addon_id).await;
    Ok(AxumJson(value))
}

async fn delete_addon_storage(
    State(repository): State<AddonStorageRepository>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path((addon_id, storage_key)): Path<(String, String)>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    crate::addons::validate_addon_storage_namespace(&addon_id)
        .and(crate::addons::validate_addon_storage_key(&storage_key))
        .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    let deleted = repository.delete(&addon_id, &storage_key).await.map_err(|error| {
        log::error!("addon storage delete failed: {error}");
        internal_server_error()
    })?;
    crate::pg_notify::invalidate_addon(&addon_id).await;
    Ok(AxumJson(serde_json::json!({ "deleted": deleted })))
}

async fn list_addons() -> Result<AxumJson<Vec<AddonRecord>>, (StatusCode, String)> {
    crate::addons::list()
        .map(AxumJson)
        .map_err(addon_error_response)
}

async fn list_addon_execution_approvals(
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
) -> Result<AxumJson<Vec<crate::addon_capabilities::AddonApprovalRecord>>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    crate::addon_capabilities::AddonApprovalStore::list()
        .map(AxumJson)
        .map_err(|error| {
            log::error!("addon approval listing failed: {error}");
            internal_server_error()
        })
}

async fn get_addon_execution_approval(
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<crate::addon_capabilities::AddonApprovalRecord>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    crate::addon_capabilities::AddonApprovalStore::load(&id)
        .map(AxumJson)
        .map_err(|error| {
            if error == "Approval record not found" {
                (StatusCode::NOT_FOUND, error)
            } else {
                log::error!("addon approval read failed: {error}");
                internal_server_error()
            }
        })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateAddonExecutionApproval {
    addon_id: String,
    addon_version: String,
    artifact_digest: String,
    request: crate::addon_capabilities::AddonExecutionRequest,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapabilityApprovalUpdate {
    approved: Vec<bool>,
}

async fn create_addon_execution_approval(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    AxumJson(payload): AxumJson<CreateAddonExecutionApproval>,
) -> Result<AxumJson<crate::addon_capabilities::AddonApprovalRecord>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    if let Ok(existing) = crate::addon_capabilities::AddonApprovalStore::load(&payload.addon_id) {
        if existing.state != crate::addon_capabilities::ApprovalState::Pending {
            return Err((
                StatusCode::CONFLICT,
                "An approval already exists for this add-on".to_string(),
            ));
        }
        return Err((
            StatusCode::CONFLICT,
            "An approval is already pending for this add-on".to_string(),
        ));
    }
    let record = crate::addon_capabilities::AddonApprovalRecord::pending(
        &payload.addon_id,
        &payload.addon_version,
        &payload.artifact_digest,
        payload.request,
    )
    .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid approval request".to_string()))?;
    crate::addon_capabilities::AddonApprovalStore::save(&record)
        .map_err(|error| {
            log::error!("addon approval save failed: {error}");
            internal_server_error()
        })?;
    audit_trusted_service_stage_event(
        &state,
        &principal,
        "addon_execution_approval",
        &record.addon_id,
        "pending",
        Some("execution approval staged for administrator review"),
    )
    .await
    .map_err(|_| internal_server_error())?;
    Ok(AxumJson(record))
}

async fn update_addon_execution_capabilities(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
    AxumJson(payload): AxumJson<CapabilityApprovalUpdate>,
) -> Result<AxumJson<crate::addon_capabilities::AddonApprovalRecord>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    let mut record = crate::addon_capabilities::AddonApprovalStore::load(&id)
        .map_err(|_| (StatusCode::NOT_FOUND, "Approval record not found".to_string()))?;
    if record.state != crate::addon_capabilities::ApprovalState::Pending {
        return Err((StatusCode::CONFLICT, "Approval is already finalized".to_string()));
    }
    if payload.approved.len() != record.request.capabilities.len() {
        return Err((StatusCode::BAD_REQUEST, "Capability approval count mismatch".to_string()));
    }
    for (index, approved) in payload.approved.into_iter().enumerate() {
        record
            .set_capability_approved(index, approved)
            .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid capability approval".to_string()))?;
    }
    crate::addon_capabilities::AddonApprovalStore::save(&record)
        .map_err(|_| internal_server_error())?;
    audit_trusted_service_stage_event(
        &state,
        &principal,
        "addon_execution_approval",
        &record.addon_id,
        "capabilities_updated",
        Some("capability decisions updated"),
    )
    .await
    .map_err(|_| internal_server_error())?;
    Ok(AxumJson(record))
}

async fn approve_addon_execution_approval(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<crate::addon_capabilities::AddonApprovalRecord>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    let mut record = crate::addon_capabilities::AddonApprovalStore::load(&id)
        .map_err(|_| (StatusCode::NOT_FOUND, "Approval record not found".to_string()))?;
    let timestamp = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    record
        .approve(&principal.username, &timestamp)
        .map_err(|_| (StatusCode::BAD_REQUEST, "Approval request rejected".to_string()))?;
    crate::addon_capabilities::AddonApprovalStore::save(&record)
        .map_err(|_| internal_server_error())?;
    audit_trusted_service_stage_event(
        &state,
        &principal,
        "addon_execution_approval",
        &record.addon_id,
        "approved",
        Some("administrator approved requested execution capabilities"),
    )
    .await
    .map_err(|_| internal_server_error())?;
    Ok(AxumJson(record))
}

async fn revoke_addon_execution_approval(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<crate::addon_capabilities::AddonApprovalRecord>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    let mut record = crate::addon_capabilities::AddonApprovalStore::load(&id)
        .map_err(|_| (StatusCode::NOT_FOUND, "Approval record not found".to_string()))?;
    let timestamp = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    record
        .revoke(&principal.username, &timestamp)
        .map_err(|_| (StatusCode::BAD_REQUEST, "Approval revocation rejected".to_string()))?;
    crate::addon_capabilities::AddonApprovalStore::save(&record)
        .map_err(|_| internal_server_error())?;
    audit_trusted_service_stage_event(
        &state,
        &principal,
        "addon_execution_approval",
        &record.addon_id,
        "revoked",
        Some("administrator revoked execution approval"),
    )
    .await
    .map_err(|_| internal_server_error())?;
    Ok(AxumJson(record))
}

fn parse_addon_execution_target(
    target: &str,
) -> Result<crate::addon_capabilities::ExecutionTarget, (StatusCode, String)> {
    match target {
        "server" => Ok(crate::addon_capabilities::ExecutionTarget::Server),
        "client" => Ok(crate::addon_capabilities::ExecutionTarget::Client),
        _ => Err((StatusCode::BAD_REQUEST, "Invalid execution target".to_string())),
    }
}

async fn approve_addon_execution_target(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path((id, target)): Path<(String, String)>,
) -> Result<AxumJson<crate::addon_capabilities::AddonApprovalRecord>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    let target = parse_addon_execution_target(&target)?;
    let mut record = crate::addon_capabilities::AddonApprovalStore::load(&id)
        .map_err(|_| (StatusCode::NOT_FOUND, "Approval record not found".to_string()))?;
    let timestamp = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    record
        .approve_target(target, &principal.username, &timestamp)
        .map_err(|_| (StatusCode::BAD_REQUEST, "Target approval rejected".to_string()))?;
    crate::addon_capabilities::AddonApprovalStore::save(&record)
        .map_err(|_| internal_server_error())?;
    audit_trusted_service_stage_event(
        &state,
        &principal,
        "addon_execution_approval",
        &record.addon_id,
        "target_approved",
        Some("administrator approved one execution target"),
    )
    .await
    .map_err(|_| internal_server_error())?;
    Ok(AxumJson(record))
}

async fn revoke_addon_execution_target(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path((id, target)): Path<(String, String)>,
) -> Result<AxumJson<crate::addon_capabilities::AddonApprovalRecord>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    let target = parse_addon_execution_target(&target)?;
    let mut record = crate::addon_capabilities::AddonApprovalStore::load(&id)
        .map_err(|_| (StatusCode::NOT_FOUND, "Approval record not found".to_string()))?;
    let timestamp = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    record
        .revoke_target(target, &principal.username, &timestamp)
        .map_err(|_| (StatusCode::BAD_REQUEST, "Target revocation rejected".to_string()))?;
    crate::addon_capabilities::AddonApprovalStore::save(&record)
        .map_err(|_| internal_server_error())?;
    audit_trusted_service_stage_event(
        &state,
        &principal,
        "addon_execution_approval",
        &record.addon_id,
        "target_revoked",
        Some("administrator revoked one execution target"),
    )
    .await
    .map_err(|_| internal_server_error())?;
    Ok(AxumJson(record))
}

async fn list_addon_widget_types() -> Result<AxumJson<Vec<AddonWidgetRegistration>>, (StatusCode, String)> {
    crate::addons::enabled_widget_registrations()
        .map(AxumJson)
        .map_err(addon_error_response)
}

const TRUSTED_SERVICE_UNAVAILABLE: &str = "Trusted server services are not available: add-on execution was never enabled and the staging/runtime code was removed (add-on revamp, Phase 0). Existing staged data is left untouched.";

/// Compatibility shim: always an empty list (nothing can be staged any more).
async fn list_trusted_service_stages(
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
) -> Result<AxumJson<Vec<serde_json::Value>>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    Ok(AxumJson(Vec::new()))
}

/// Compatibility shim: always an empty list (there is no runtime registry).
async fn list_trusted_service_runtime(
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
) -> Result<AxumJson<Vec<serde_json::Value>>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    Ok(AxumJson(Vec::new()))
}

/// Compatibility shim for the removed stage/approve/disable/remove routes.
async fn trusted_service_unavailable(
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
) -> Result<StatusCode, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    Err((StatusCode::GONE, TRUSTED_SERVICE_UNAVAILABLE.to_string()))
}

async fn upload_addon_package(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    multipart: Multipart,
) -> Result<(StatusCode, AxumJson<AddonRecord>), (StatusCode, String)> {
    upload_addon_package_with_mode(&state, &principal, multipart, false).await
}

async fn update_addon_package(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    multipart: Multipart,
) -> Result<(StatusCode, AxumJson<AddonRecord>), (StatusCode, String)> {
    upload_addon_package_with_mode(&state, &principal, multipart, true).await
}

async fn rollback_addon_handler(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<AddonRecord>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    let record = match crate::addons::rollback_addon(&id) {
        Ok(record) => record,
        Err(error) => {
            if let Err(audit_error) = audit_trusted_service_stage_event(
                &state,
                &principal,
                "addon_rollback",
                &id,
                "failure",
                Some("rollback rejected"),
            )
            .await
            {
                log::error!("addon rollback failure audit persistence failed: {audit_error}");
            }
            return Err(addon_error_response(error));
        }
    };
    audit_trusted_service_stage_event(
        &state,
        &principal,
        "addon_rollback",
        &id,
        "success",
        None,
    )
    .await
    .map_err(|error| {
        log::error!("addon rollback audit persistence failed: {error}");
        internal_server_error()
    })?;
    Ok(AxumJson(record))
}

async fn rollback_signed_client_package_handler(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<AddonRecord>, (StatusCode, String)> {
    require_addon_storage_admin(&principal)?;
    let record = match crate::addons::rollback_signed_client_package(&id) {
        Ok(record) => record,
        Err(error) => {
            if let Err(audit_error) = audit_trusted_service_stage_event(
                &state,
                &principal,
                "signed_client_package_rollback",
                &id,
                "failure",
                Some("rollback rejected"),
            )
            .await
            {
                log::error!("signed client package rollback failure audit persistence failed: {audit_error}");
            }
            return Err(addon_error_response(error));
        }
    };
    audit_trusted_service_stage_event(
        &state,
        &principal,
        "signed_client_package_rollback",
        &id,
        "success",
        None,
    )
    .await
    .map_err(|error| {
        log::error!("signed client package rollback audit persistence failed: {error}");
        internal_server_error()
    })?;
    Ok(AxumJson(record))
}

async fn upload_addon_package_with_mode(
    state: &RuntimeState,
    principal: &crate::middleware::AuthenticatedPrincipal,
    mut multipart: Multipart,
    update: bool,
) -> Result<(StatusCode, AxumJson<AddonRecord>), (StatusCode, String)> {
    const MAX_ADDON_PACKAGE_UPLOAD_BYTES: usize = 8 * 1024 * 1024;
    let package_path = std::env::temp_dir().join(format!("screentra-addon-{}.tar.gz", Uuid::new_v4()));
    let mut received = false;
    let mut file = fs::File::create(&package_path).map_err(|_| internal_server_error())?;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| (StatusCode::BAD_REQUEST, "Unable to read addon package upload".to_string()))?
    {
        if received {
            let _ = fs::remove_file(&package_path);
            return Err((
                StatusCode::BAD_REQUEST,
                "Addon package upload must contain exactly one file".to_string(),
            ));
        }
        received = true;
        let mut field = field;
        let mut total = 0usize;
        while let Some(chunk) = field
            .chunk()
            .await
            .map_err(|_| (StatusCode::BAD_REQUEST, "Unable to read addon package upload".to_string()))?
        {
            if total.saturating_add(chunk.len()) > MAX_ADDON_PACKAGE_UPLOAD_BYTES {
                let _ = fs::remove_file(&package_path);
                return Err((
                    StatusCode::BAD_REQUEST,
                    "Addon package upload is too large".to_string(),
                ));
            }
            total = total.saturating_add(chunk.len());
            file.write_all(&chunk).map_err(|_| internal_server_error())?;
        }
    }
    file.flush().map_err(|_| internal_server_error())?;
    drop(file);
    if !received {
        let _ = fs::remove_file(&package_path);
        return Err((
            StatusCode::BAD_REQUEST,
            "Addon package upload is empty".to_string(),
        ));
    }
    let result = if update {
        crate::addons::update_signed_client_package(&package_path)
    } else {
        crate::addons::install_signed_client_package(&package_path)
    };
    let _ = fs::remove_file(&package_path);
    let event_type = if update { "addon.update" } else { "addon.install" };
    match result {
        Ok(record) => {
            let detail = format!("kind=signed_client_package version={}", record.manifest.version);
            audit_addon_event(state, principal, event_type, &record.manifest.id, "success", &detail).await;
            let status = if update {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            };
            Ok((status, AxumJson(record)))
        }
        Err(error) => {
            audit_addon_event(
                state,
                principal,
                event_type,
                "unknown",
                "failure",
                "kind=signed_client_package rejected",
            )
            .await;
            Err(addon_error_response(error))
        }
    }
}

async fn install_addon(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Json(manifest): Json<AddonManifest>,
) -> Result<(StatusCode, AxumJson<AddonRecord>), (StatusCode, String)> {
    let (id, version) = (manifest.id.clone(), manifest.version.clone());
    match crate::addons::install(manifest) {
        Ok(record) => {
            audit_addon_event(&state, &principal, "addon.install", &id, "success", &format!("kind=declarative version={version}")).await;
            Ok((StatusCode::CREATED, AxumJson(record)))
        }
        Err(error) => {
            audit_addon_event(&state, &principal, "addon.install", &id, "failure", "kind=declarative rejected").await;
            Err(addon_error_response(error))
        }
    }
}

async fn update_addon(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
    Json(manifest): Json<AddonManifest>,
) -> Result<AxumJson<AddonRecord>, (StatusCode, String)> {
    if id != manifest.id {
        return Err((
            StatusCode::BAD_REQUEST,
            "Addon path ID must match manifest ID".to_string(),
        ));
    }
    let version = manifest.version.clone();
    match crate::addons::update(manifest) {
        Ok(record) => {
            audit_addon_event(&state, &principal, "addon.update", &id, "success", &format!("kind=declarative version={version}")).await;
            Ok(AxumJson(record))
        }
        Err(error) => {
            audit_addon_event(&state, &principal, "addon.update", &id, "failure", "kind=declarative rejected").await;
            Err(addon_error_response(error))
        }
    }
}

async fn set_addon_enabled_audited(
    state: &RuntimeState,
    principal: &crate::middleware::AuthenticatedPrincipal,
    id: &str,
    enabled: bool,
) -> Result<AxumJson<AddonRecord>, (StatusCode, String)> {
    let event_type = if enabled { "addon.enable" } else { "addon.disable" };
    match crate::addons::set_enabled(id, enabled) {
        Ok(record) => {
            crate::pg_notify::invalidate_addon(id).await;
            audit_addon_event(state, principal, event_type, id, "success", &format!("version={}", record.manifest.version)).await;
            Ok(AxumJson(record))
        }
        Err(error) => {
            audit_addon_event(state, principal, event_type, id, "failure", "rejected").await;
            Err(addon_error_response(error))
        }
    }
}

async fn enable_addon(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<AddonRecord>, (StatusCode, String)> {
    set_addon_enabled_audited(&state, &principal, &id, true).await
}

async fn disable_addon(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<AddonRecord>, (StatusCode, String)> {
    set_addon_enabled_audited(&state, &principal, &id, false).await
}

async fn delete_addon(
    State(storage): State<AddonStorageRepository>,
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    let deleted_storage = storage.delete_namespace(&id).await.map_err(|error| {
        log::error!("addon storage cleanup failed before addon removal: {error}");
        internal_server_error()
    })?;
    crate::addons::remove_legacy_trusted_service_data(&id).map_err(|error| {
        log::error!("legacy trusted service data cleanup failed before addon removal: {error}");
        internal_server_error()
    })?;
    if let Err(error) = crate::addons::remove(&id) {
        audit_addon_event(&state, &principal, "addon.remove", &id, "failure", "rejected").await;
        return Err(addon_error_response(error));
    }
    crate::pg_notify::invalidate_addon(&id).await;
    log::info!("removed addon id={} storage_rows={deleted_storage}", id);
    audit_addon_event(&state, &principal, "addon.remove", &id, "success", &format!("storage_rows={deleted_storage}")).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn system_status() -> AxumJson<SystemStatus> {
    AxumJson(get_system_status())
}

// ── Refresh handlers ────────────────────────────────────────

async fn get_refresh(
    State(repository): State<ClientRepository>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    let epoch = repository
        .get_refresh_epoch()
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(serde_json::json!({"epoch": epoch})))
}

async fn bump_refresh(
    State(repository): State<ClientRepository>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    let epoch = repository
        .bump_refresh_epoch()
        .await
        .map_err(|_| internal_server_error())?;
    crate::pg_notify::invalidate_all().await;
    Ok(AxumJson(serde_json::json!({"epoch": epoch})))
}

// ── Clear Chrome Cache + Restart Browser ─────────────────────

async fn clear_cache() -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    use tokio::process::Command;

    // Kill Chrome processes
    let mut pkill = Command::new("pkill");
    pkill.args(["-9", "chrome"]);
    let _ = bounded_async_status(pkill, Duration::from_secs(30)).await;

    // Clear cache directories
    let cache_dirs = ["/tmp/chrome-cache-1", "/tmp/chrome-cache-2"];
    for dir in &cache_dirs {
        let _ = std::fs::remove_dir_all(dir);
    }

    // Clear Chrome Default Cache directories
    let _ = std::fs::remove_dir_all("/home/thor/.config/google-chrome-1/Default/Cache");
    let _ = std::fs::remove_dir_all("/home/thor/.config/google-chrome-2/Default/Cache");

    // Restart the OS-level Chromium kiosk-mode service
    let mut restart = Command::new("sudo");
    restart.args(["systemctl", "restart", "signage-kiosk.service"]); // OS-level Chromium kiosk mode — see signage-kiosk.service
    let _ = bounded_async_status(restart, Duration::from_secs(30)).await;

    Ok(AxumJson(
        serde_json::json!({"ok": true, "message": "Cache cleared and browser restarted"}),
    ))
}

// ── Player Log ──────────────────────────────────────────────

const MAX_PLAYER_LOG_MESSAGE_BYTES: usize = 4096;

fn bounded_player_log_message(msg: &str) -> String {
    let sanitized: String = msg.chars().filter(|character| !character.is_control()).collect();
    if sanitized.len() <= MAX_PLAYER_LOG_MESSAGE_BYTES {
        return sanitized;
    }
    let mut end = MAX_PLAYER_LOG_MESSAGE_BYTES;
    while end > 0 && !sanitized.is_char_boundary(end) {
        end -= 1;
    }
    sanitized[..end].to_string()
}

async fn player_log(AxumJson(body): AxumJson<serde_json::Value>) -> AxumJson<serde_json::Value> {
    let msg = body.get("msg").and_then(|v| v.as_str()).unwrap_or("");
    let msg = bounded_player_log_message(msg);
    log::info!("[PLAYER] {}", msg);
    AxumJson(serde_json::json!({"ok":true}))
}

// ── ICS Proxy ───────────────────────────────────────────────

pub(crate) fn disallowed_proxy_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback() || v4.is_private() || v4.is_link_local()
                || v4.is_unspecified() || v4.is_broadcast() || v4.is_multicast()
                || o[0] == 0 || (o[0] == 100 && (64..=127).contains(&o[1]))
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 192 && o[1] == 0 && o[2] == 2)
                || (o[0] == 198 && o[1] == 51 && o[2] == 100)
                || (o[0] == 203 && o[1] == 0 && o[2] == 113)
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) || o[0] >= 240
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4() {
                return disallowed_proxy_ip(std::net::IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            v6.is_loopback() || v6.is_unspecified() || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

/// Syntax and host-name checks for an ICS proxy URL. Returns the lower-cased host and port.
fn parse_proxy_target(url: &str) -> Result<(String, u16), String> {
    if url.len() > 2048 || url.chars().any(|character| character.is_control()) {
        return Err("Invalid url".to_string());
    }
    let parsed = url::Url::parse(url).map_err(|e| format!("Invalid url: {}", e))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Disallowed url credentials".to_string());
    }
    match parsed.scheme() {
        "http" | "https" => {}
        other => return Err(format!("Disallowed url scheme: {}", other)),
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "url has no host".to_string())?
        .to_string();
    let host_lower = host.to_lowercase();
    if host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower.ends_with(".local")
    {
        return Err("Disallowed url host".to_string());
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    Ok((host_lower, port))
}

/// Reject the target when any resolved address is private, loopback or otherwise internal, and
/// pin the request to the first address (prevents DNS rebinding between validation and fetch).
fn pin_proxy_target(
    host: String,
    port: u16,
    addrs: &[std::net::IpAddr],
) -> Result<(String, u16, std::net::IpAddr), String> {
    if addrs.is_empty() {
        return Err("dns resolve returned no addresses".to_string());
    }
    for ip in addrs {
        if disallowed_proxy_ip(*ip) {
            return Err("Disallowed url host".to_string());
        }
    }
    Ok((host, port, addrs[0]))
}

/// Validate an ICS proxy URL, resolving its host with the async resolver (no blocking DNS
/// lookup on a runtime worker thread).
async fn validate_proxy_url(url: &str) -> Result<(String, u16, std::net::IpAddr), String> {
    let (host, port) = parse_proxy_target(url)?;
    // IPv6 literals arrive bracketed from host_str(); lookup_host wants them bare.
    let lookup_host_name = host.trim_start_matches('[').trim_end_matches(']').to_string();
    let addrs: Vec<std::net::IpAddr> = tokio::net::lookup_host((lookup_host_name.as_str(), port))
        .await
        .map_err(|e| format!("dns resolve failed: {}", e))?
        .map(|sa| sa.ip())
        .collect();
    pin_proxy_target(host, port, &addrs)
}


#[derive(Debug, Deserialize)]
struct IcsProxyQuery {
    layout_id: String,
    widget_id: String,
}

async fn ics_proxy(
    State(repository): State<ClientRepository>,
    axum::extract::Query(params): axum::extract::Query<IcsProxyQuery>,
) -> Result<String, (StatusCode, String)> {
    validate_optional_layout_id(Some(&params.layout_id))?;
    if params.widget_id.trim().is_empty()
        || params.widget_id.len() > 128
        || params.widget_id.chars().any(|character| character.is_control())
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid widget identifier".to_string()));
    }
    let layout = repository
        .get_layout(&params.layout_id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "Layout not found".to_string()))?;
    let url = calendar_source_url(&layout, &params.widget_id)
        .ok_or((StatusCode::NOT_FOUND, "Calendar source not found".to_string()))?;

    let (resolved_host, resolved_port, resolved_ip) = validate_proxy_url(&url).await.map_err(|reason| {
        log::warn!("proxy URL rejected: {reason}");
        let status =
            if reason.starts_with("dns resolve") || reason == "dns resolve returned no addresses" {
                StatusCode::BAD_GATEWAY
            } else {
                StatusCode::BAD_REQUEST
            };
        (status, "Proxy URL unavailable".to_string())
    })?;

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .connect_timeout(std::time::Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("DigitalSignage/1.0")
        .resolve(
            &resolved_host,
            std::net::SocketAddr::new(resolved_ip, resolved_port),
        )
        .build()
        .map_err(|_| internal_server_error())?;

    let res = client
        .get(&url)
        .header("User-Agent", "DigitalSignage/1.0")
        .send()
        .await
        .map_err(|e| {
            log::warn!("proxy request failed: {e}");
            (StatusCode::BAD_GATEWAY, "Upstream unavailable".to_string())
        })?;

    let status = res.status();
    if !status.is_success() {
        log::warn!("proxy upstream returned status {status}");
        return Err((StatusCode::BAD_GATEWAY, "Upstream unavailable".to_string()));
    }

    // Stream the body so an upstream cannot force an unbounded allocation.
    const MAX_BYTES: usize = 4 * 1024 * 1024;
    if res.content_length().is_some_and(|n| n > MAX_BYTES as u64) {
        return Err((StatusCode::BAD_GATEWAY, "upstream too large".to_string()));
    }
    let mut stream = res.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|e| {
                log::warn!("proxy response read failed: {e}");
                (StatusCode::BAD_GATEWAY, "Upstream unavailable".to_string())
            })?;
        if bytes.len().saturating_add(chunk.len()) > MAX_BYTES {
            return Err((StatusCode::BAD_GATEWAY, "upstream too large".to_string()));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes)
        .map_err(|_| (StatusCode::BAD_GATEWAY, "upstream body was not valid UTF-8".to_string()))
}

// ---- News feed headlines ----
//
// Read the cached headlines for a feed URL. Used by the player and by
// /news-template.html when rendering a News widget that uses a
// template. The url is the feed URL; we look it up in the news_feeds
// cache and return whatever is currently there (could be empty if the
// maintenance loop has not fetched it yet).
//
// Always returns 200 with a JSON body. Missing/empty rows return
// {"headlines": [], "title": "", "last_fetched_at": ""} so the caller
// can render an "empty" state without special-casing 404s.
async fn get_news_headlines(
    State(repository): State<ClientRepository>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> AxumJson<serde_json::Value> {
    let url = params.get("url").cloned().unwrap_or_default();
    if url.len() > 2048 || url.chars().any(|character| character.is_control()) {
        return AxumJson(serde_json::json!({
            "url": "",
            "title": "",
            "headlines": [],
            "last_fetched_at": "",
            "last_error": null,
        }));
    }
    let empty = serde_json::json!({
        "url": url,
        "title": "",
        "headlines": [],
        "last_fetched_at": "",
        "last_error": null,
    });
    if url.is_empty() {
        return AxumJson(empty);
    }
    let row = match repository.get_news_feed(&url).await {
        Ok(Some(r)) => r,
        Ok(None) => return AxumJson(empty),
        Err(e) => {
            log::warn!("get_news_headlines({url}) failed: {e}");
            return AxumJson(empty);
        }
    };
    // headlines_json is always a JSON array (per the upsert path); if
    // it's empty or malformed, surface an empty array.
    let headlines: serde_json::Value = serde_json::from_str(&row.headlines_json)
        .unwrap_or_else(|_| serde_json::json!([]));
    let last_error = row.last_error.as_ref().map(|_| "Feed unavailable");
    AxumJson(serde_json::json!({
        "url": row.url,
        "title": row.title,
        "headlines": headlines,
        "last_fetched_at": row.last_fetched_at,
        "last_error": last_error,
    }))
}

// Admin-only manual refresh of all news feeds. Walks the news_feeds
// table and immediately re-fetches every entry, ignoring the 5-minute
// staleness window.
async fn post_news_refresh(
    State(repository): State<ClientRepository>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    let feeds = repository
        .list_news_feeds()
        .await
        .map_err(|_| internal_server_error())?;
    if feeds.is_empty() {
        return Ok(AxumJson(serde_json::json!({
            "refreshed": 0,
            "errors": 0,
            "message": "no feeds registered",
        })));
    }
    let n = feeds.len();
    let fetches = tokio::task::spawn_blocking(move || {
        let client = reqwest::blocking::Client::builder()
            .user_agent("Screentra Cast/1.0 (news-ticker; +https://github.com/ripley-kiosk)")
            .timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string());
        feeds
            .into_iter()
            .map(|feed| {
                let result = match &client {
                    Ok(client) => crate::news::fetch_one_update_with_client(client, &feed),
                    Err(error) => Err(error.clone()),
                };
                (feed, result)
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|_| internal_server_error())?;

    let mut refreshed = 0usize;
    let mut errors = 0usize;
    let mut error_details: Vec<serde_json::Value> = Vec::new();
    for (feed, result) in fetches {
        match result {
            Ok(update) => {
                let persist = if update.not_modified {
                    repository
                        .mark_news_feed_fetched(&feed.url, &chrono::Utc::now().to_rfc3339())
                        .await
                } else {
                    repository
                        .upsert_news_feed(
                            &feed.url,
                            &update.title,
                            &update.headlines_json,
                            update.new_etag.as_deref(),
                            update.new_last_modified.as_deref(),
                        )
                        .await
                };
                match persist {
                    Ok(()) => {
                        if !update.not_modified {
                            refreshed += 1;
                        }
                    }
                    Err(error) => {
                        errors += 1;
                        log::error!("news feed refresh persistence failed for configured feed: {error}");
                        error_details.push(serde_json::json!({ "error": "feed refresh failed" }));
                    }
                }
            }
            Err(error) => {
                errors += 1;
                let _ = repository.record_news_feed_error(&feed.url, &error).await;
                log::error!("news feed refresh failed for configured feed: {error}");
                error_details.push(serde_json::json!({ "error": "feed refresh failed" }));
            }
        }
    }
    Ok(AxumJson(serde_json::json!({
        "refreshed": refreshed,
        "errors": errors,
        "error_details": error_details,
        "feeds_total": n,
    })))
}

// ── Template handlers ───────────────────────────────────────

const MAX_TEMPLATE_ID_BYTES: usize = 128;

fn validate_template_id(id: &str) -> Result<(), (StatusCode, String)> {
    if id.trim().is_empty()
        || id.len() > MAX_TEMPLATE_ID_BYTES
        || id.chars().any(|character| character.is_control())
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid template identifier".to_string()));
    }
    Ok(())
}

async fn list_templates(
    State(repository): State<ClientRepository>,
) -> Result<AxumJson<Vec<TemplateMeta>>, (StatusCode, String)> {
    repository.list_templates().await
        .map(AxumJson)
        .map_err(|_| internal_server_error())
}

async fn get_template(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_template_id(&id)?;
    let json: Option<String> = repository
        .get_template(&id)
        .await
        .map_err(|_| internal_server_error())?;
    match json.as_deref() {
        Some(j) => {
            let parsed: serde_json::Value =
                serde_json::from_str(j).unwrap_or(serde_json::Value::Null);
            Ok(AxumJson(parsed))
        }
        None => Err((StatusCode::NOT_FOUND, "Template not found".to_string())),
    }
}

async fn create_template(
    State(repository): State<ClientRepository>,
    AxumJson(body): AxumJson<serde_json::Value>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    let id = body
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("Untitled")
        .to_string();
    let category = body
        .get("category")
        .and_then(|v| v.as_str())
        .unwrap_or("general")
        .to_string();
    let mut layout_value = body.get("layout").cloned().unwrap_or(serde_json::Value::Null);
    if let Some(obj) = layout_value.as_object_mut() {
        obj.entry("id").or_insert(serde_json::json!("pending"));
        obj.entry("name").or_insert(serde_json::json!(name.clone()));
        obj.entry("widgets").or_insert(serde_json::json!([]));
    }
    if let Ok(mut layout) = serde_json::from_value::<Layout>(layout_value.clone()) {
        crate::page_templates::strip_live_links(&mut layout);
        layout_value = serde_json::to_value(&layout).map_err(|_| internal_server_error())?;
    }
    let layout_json = serde_json::to_string(&layout_value)
        .map_err(|_| internal_server_error())?;

    let final_id = if id.is_empty() {
        Uuid::new_v4().to_string()
    } else {
        id
    };
    validate_template_id(&final_id)?;
    let now = Utc::now().to_rfc3339();

    repository.save_template(&final_id, &name, &category, false, &layout_json, &now)
        .await
        .map_err(|_| internal_server_error())?;

    Ok(AxumJson(
        serde_json::json!({"id": final_id, "name": name, "category": category}),
    ))
}

async fn delete_template(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    validate_template_id(&id)?;
    repository.delete_template(&id)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(StatusCode::NO_CONTENT)
}

// ── Display Override handlers ───────────────────────────────

async fn get_overrides(
    State(repository): State<ClientRepository>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    let overrides = repository
        .get_display_overrides()
        .await
        .map_err(|_| internal_server_error())?;
    let map: serde_json::Map<String, serde_json::Value> = overrides
        .into_iter()
        .map(|(k, (w, h))| (k, serde_json::json!({"width": w, "height": h})))
        .collect();
    Ok(AxumJson(serde_json::Value::Object(map)))
}

async fn set_override(
    State(repository): State<ClientRepository>,
    AxumJson(body): AxumJson<serde_json::Value>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    let display = body
        .get("display")
        .and_then(|v| v.as_str())
        .ok_or((StatusCode::BAD_REQUEST, "Missing display".to_string()))?;
    validate_display_identifier(display)
        .map_err(|status| (status, "Invalid display identifier".to_string()))?;
    let width = body
        .get("width")
        .and_then(|v| v.as_u64())
        .filter(|value| (1..=16_384).contains(value))
        .ok_or((StatusCode::BAD_REQUEST, "Invalid width".to_string()))? as u32;
    let height = body
        .get("height")
        .and_then(|v| v.as_u64())
        .filter(|value| (1..=16_384).contains(value))
        .ok_or((StatusCode::BAD_REQUEST, "Invalid height".to_string()))? as u32;

    repository
        .set_display_override(display, width, height)
        .await
        .map_err(|_| internal_server_error())?;
    crate::pg_notify::publish_override(crate::pg_notify::OverrideEvent::set(
        display, width, height,
    ))
    .await;
    Ok(AxumJson(
        serde_json::json!({"display": display, "width": width, "height": height}),
    ))
}

async fn clear_override(
    State(repository): State<ClientRepository>,
    Path(display): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    validate_display_identifier(&display)
        .map_err(|status| (status, "Invalid display identifier".to_string()))?;
    repository
        .clear_display_override(&display)
        .await
        .map_err(|_| internal_server_error())?;
    crate::pg_notify::publish_override(crate::pg_notify::OverrideEvent::clear(&display)).await;
    Ok(StatusCode::NO_CONTENT)
}

// ── File Upload/List/Delete handlers ─────────────────────────

#[derive(Serialize)]
struct FileEntry {
    name: String,
    url: String,
    size: u64,
}

fn is_active_upload_name(name: &str) -> bool {
    name.rsplit_once('.')
        .map(|(_, extension)| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "html" | "htm" | "xhtml" | "js" | "mjs" | "cjs" | "css" | "svg" | "xml" | "wasm"
            )
        })
        .unwrap_or(false)
}

async fn serve_upload(
    State(state): State<RuntimeState>,
    request: axum::extract::Request,
) -> Response {
    let original_path = request.uri().path().to_string();
    let active = original_path
        .rsplit('/')
        .next()
        .map(is_active_upload_name)
        .unwrap_or(false);
    let mut request = request;
    let path_and_query = request
        .uri()
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or("/")
        .to_string();
    let query = request.uri().query().map(str::to_string);
    let mut hashed_url = false;
    if let Some((category, name)) = parse_upload_category_and_name(&original_path) {
        if crate::media_catalog::is_hashed_category(&category) {
            match crate::media_catalog::resolve_upload_name(
                &state.postgres_store(),
                &category,
                &name,
            )
            .await
            {
                Ok(Some(resolved)) => {
                    hashed_url = resolved.hashed_url;
                    if resolved.stored_name != name {
                        let mut rewritten = format!("/{category}/{}", resolved.stored_name);
                        if let Some(query) = &query {
                            rewritten.push('?');
                            rewritten.push_str(query);
                        }
                        *request.uri_mut() = rewritten
                            .parse()
                            .unwrap_or_else(|_| axum::http::Uri::from_static("/"));
                    } else {
                        let stripped = path_and_query.strip_prefix("/uploads").unwrap_or("/");
                        *request.uri_mut() = stripped
                            .parse()
                            .unwrap_or_else(|_| axum::http::Uri::from_static("/"));
                    }
                }
                Ok(None) => {
                    return StatusCode::NOT_FOUND.into_response();
                }
                Err(_) => {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
            }
        } else {
            let stripped = path_and_query.strip_prefix("/uploads").unwrap_or("/");
            *request.uri_mut() =
                stripped.parse().unwrap_or_else(|_| axum::http::Uri::from_static("/"));
        }
    } else {
        let stripped = path_and_query.strip_prefix("/uploads").unwrap_or("/");
        *request.uri_mut() = stripped.parse().unwrap_or_else(|_| axum::http::Uri::from_static("/"));
    }
    let mut response = crate::storage::default_storage().serve_uploads(request).await;
    // User uploads are public player assets. Prevent content sniffing for all
    // of them, and force potentially active formats to download instead of
    // being interpreted as same-origin documents/scripts.
    response.headers_mut().insert(
        "x-content-type-options",
        axum::http::HeaderValue::from_static("nosniff"),
    );
    if hashed_url {
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    }
    if active {
        response.headers_mut().insert(
            "content-type",
            axum::http::HeaderValue::from_static("application/octet-stream"),
        );
        response.headers_mut().insert(
            "content-disposition",
            axum::http::HeaderValue::from_static("attachment"),
        );
    }
    response
}

fn parse_upload_category_and_name(path: &str) -> Option<(String, String)> {
    let rest = path.strip_prefix("/uploads/")?;
    let (category, name) = rest.split_once('/')?;
    if category.is_empty() || name.is_empty() || name.contains('/') {
        return None;
    }
    Some((category.to_string(), name.to_string()))
}

async fn serve_media_by_hash(
    State(state): State<RuntimeState>,
    headers: HeaderMap,
    Path(sha256): Path<String>,
) -> Response {
    let Some(digest) = crate::prefetch::parse_sha256(&sha256) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let object =
        match crate::prefetch::lookup_media_by_hash(&state.client_repository(), &digest).await {
            Ok(Some(object)) => object,
            Ok(None) => return StatusCode::NOT_FOUND.into_response(),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
    let size = object.size_bytes.max(0) as u64;
    let range_header = headers
        .get(axum::http::header::RANGE)
        .and_then(|value| value.to_str().ok());
    let range = match crate::prefetch::parse_byte_range(range_header, size) {
        Ok(range) => range,
        Err(crate::prefetch::RangeError::Unsatisfiable) => {
            let mut response = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            if let Ok(value) = axum::http::HeaderValue::from_str(&format!("bytes */{size}")) {
                response
                    .headers_mut()
                    .insert(axum::http::header::CONTENT_RANGE, value);
            }
            return response;
        }
    };
    let opened = match crate::prefetch::open_hashed_media(&object, range) {
        Ok(opened) => opened,
        Err(crate::storage::StorageError::NotFound)
        | Err(crate::storage::StorageError::NotAFile)
        | Err(crate::storage::StorageError::SymlinkRejected)
        | Err(crate::storage::StorageError::InvalidPath(_)) => {
            return StatusCode::NOT_FOUND.into_response();
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let mime = object
        .content_type
        .clone()
        .or_else(|| {
            crate::media_catalog::content_type_for_ext(crate::media_catalog::extension_of(
                &object.stored_name,
            ))
            .map(str::to_string)
        })
        .unwrap_or_else(|| "application/octet-stream".to_string());
    let partial = range.is_some();
    let body_len = opened.bytes.len();
    let mut response = if partial {
        (StatusCode::PARTIAL_CONTENT, opened.bytes).into_response()
    } else {
        (StatusCode::OK, opened.bytes).into_response()
    };
    let headers_mut = response.headers_mut();
    if let Ok(value) = axum::http::HeaderValue::from_str(&mime) {
        headers_mut.insert(axum::http::header::CONTENT_TYPE, value);
    }
    headers_mut.insert(
        axum::http::header::ACCEPT_RANGES,
        axum::http::HeaderValue::from_static("bytes"),
    );
    headers_mut.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    if let Ok(value) = axum::http::HeaderValue::from_str(&format!("\"{}\"", object.sha256)) {
        headers_mut.insert(axum::http::header::ETAG, value);
    }
    headers_mut.insert(
        "x-content-type-options",
        axum::http::HeaderValue::from_static("nosniff"),
    );
    if let Ok(value) = axum::http::HeaderValue::from_str(&body_len.to_string()) {
        headers_mut.insert(axum::http::header::CONTENT_LENGTH, value);
    }
    if let Some(range) = range {
        let end = range.end_inclusive.unwrap_or(size.saturating_sub(1));
        if let Ok(value) =
            axum::http::HeaderValue::from_str(&format!("bytes {}-{}/{}", range.start, end, size))
        {
            headers_mut.insert(axum::http::header::CONTENT_RANGE, value);
        }
    }
    response
}

async fn get_prefetch_settings(
    State(repository): State<ClientRepository>,
) -> AxumJson<crate::prefetch::PrefetchSettings> {
    AxumJson(crate::prefetch::load_settings(&repository).await)
}

async fn put_prefetch_settings(
    State(repository): State<ClientRepository>,
    Json(payload): Json<crate::prefetch::PrefetchSettings>,
) -> Result<AxumJson<crate::prefetch::PrefetchSettings>, (StatusCode, String)> {
    let saved = crate::prefetch::save_settings(&repository, payload)
        .await
        .map_err(|_| internal_server_error())?;
    crate::pg_notify::invalidate_all().await;
    Ok(AxumJson(saved))
}

async fn get_client_prefetch_summary(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    Path(id): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    crate::scope::require_client_in_scope(
        &repository,
        principal.as_ref().map(|Extension(p)| p),
        &id,
    )
    .await?;
    let (_virtual, _layout, displays) = repository
        .list_client_displays(&id)
        .await
        .map_err(|_| internal_server_error())?;
    let mut summaries = Vec::new();
    let mut total_assets = 0usize;
    let mut total_bytes = 0u64;
    let mut next_needed: Option<String> = None;
    let reported = crate::prefetch::load_client_status(&repository, &id).await;
    if displays.is_empty() {
        let manifest = crate::prefetch::build_display_manifest(&repository, &id, 0)
            .await
            .map_err(|_| internal_server_error())?;
        let summary = crate::prefetch::summarize_manifest_with_status(0, &manifest, reported.as_ref());
        total_assets += summary.asset_count;
        total_bytes += summary.total_bytes;
        next_needed = summary.next_needed_at.clone();
        summaries.push(summary);
    } else {
        for display in displays {
            let manifest =
                crate::prefetch::build_display_manifest(&repository, &id, display.display_index)
                    .await
                    .map_err(|_| internal_server_error())?;
            let summary = crate::prefetch::summarize_manifest_with_status(
                display.display_index,
                &manifest,
                reported.as_ref(),
            );
            total_assets += summary.asset_count;
            total_bytes += summary.total_bytes;
            if let Some(needed) = summary.next_needed_at.clone() {
                next_needed = Some(match next_needed {
                    Some(current) if current <= needed => current,
                    _ => needed,
                });
            }
            summaries.push(summary);
        }
    }
    Ok(AxumJson(serde_json::json!({
        "client_id": id,
        "asset_count": total_assets,
        "total_bytes": total_bytes,
        "next_needed_at": next_needed,
        "staged_status": crate::prefetch::staged_status_label(reported.as_ref(), total_assets),
        "prefetch": reported,
        "displays": summaries,
    })))
}

fn uploads_dir(category: &str) -> Result<PathBuf, (StatusCode, String)> {
    // Allowlist categories and reject anything that could escape the uploads root.
    // Categories are part of the URL path and attacker-controlled without auth.
    const ALLOWED: &[&str] = &["images", "videos", "audio", "templates", "icons", "misc"];
    if !ALLOWED.contains(&category) {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Invalid category: {}", category),
        ));
    }
    if category.is_empty()
        || category == "."
        || category == ".."
        || category.contains('/')
        || category.contains('\\')
        || category.contains('\0')
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid category".to_string()));
    }
    crate::storage::default_storage()
        .contained_category_dir(category)
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid category".to_string()))
}

const MAX_UPLOAD_FILENAME_BYTES: usize = 256;

fn safe_filename(name: &str) -> Result<String, (StatusCode, String)> {
    let last = name.rsplit('/').next().unwrap_or(name);
    let last = last.rsplit('\\').next().unwrap_or(last);
    if last.is_empty()
        || last.len() > MAX_UPLOAD_FILENAME_BYTES
        || last == "."
        || last == ".."
        || last.contains('/')
        || last.contains('\\')
        || last.contains('\0')
        || last.chars().any(|c| c.is_control())
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid filename".to_string()));
    }
    Ok(last.to_string())
}

fn sanitized_download_stem(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
            out.push(c);
        } else if c.is_whitespace() {
            out.push('_');
        }
    }
    let out = out.trim_matches(['.', '_', '-']).to_string();
    if out.is_empty() {
        "widget-preset".to_string()
    } else {
        out
    }
}

fn is_local_upload_url(url: &str) -> bool {
    let u = url.trim();
    if !(u.starts_with("/uploads/images/") || u.starts_with("/uploads/icons/")) {
        return false;
    }
    !u.contains("..") && !u.contains('\0') && !u.contains('\\')
}

/// Widget types that are simple enough to keep hardcoded defaults only.
/// Widget templates (presets) are not allowed for these because users
/// would just be re-creating the same hardcoded defaults the system
/// already applies when the widget is added to a layout.
// Widget types that are simple enough to keep hardcoded defaults only.
// Widget templates (presets) are not allowed for these because users
// would just be re-creating the same hardcoded defaults the system
// already applies when the widget is added to a layout.
//
// "weather", "calendar", and "webpage" (the Embed widget, including RSS) are
// intentionally NOT in this list - those are the "complex" widgets
// that have their own internal template_elements composition, and the
// Widget Templates editor is the place users build their layouts.
const RESTRICTED_PRESET_TYPES: &[&str] = &[
    "text",
    "image",
    "video",
    "clock",
    "date",
    "datetime",
    "countdown",
];

fn validate_preset_type(widget_type: &str) -> Result<(), (StatusCode, String)> {
    if RESTRICTED_PRESET_TYPES.contains(&widget_type) {
        return Err((
            StatusCode::BAD_REQUEST,
            format!(
                "Widget templates are not allowed for '{}' — this widget type uses hardcoded defaults.",
                widget_type
            ),
        ));
    }
    Ok(())
}

const MAX_WIDGET_PRESET_PROPS_BYTES: usize = 256 * 1024;

fn validate_widget_preset_id(id: &str) -> Result<(), (StatusCode, String)> {
    if id.trim().is_empty() || id.len() > 128 || id.chars().any(|character| character.is_control()) {
        return Err((StatusCode::BAD_REQUEST, "Invalid widget preset identifier".to_string()));
    }
    Ok(())
}

fn validate_widget_preset_fields(
    name: &str,
    widget_type: &str,
    props: &serde_json::Value,
) -> Result<(), (StatusCode, String)> {
    if name.trim().is_empty() || name.len() > 256 {
        return Err((StatusCode::BAD_REQUEST, "invalid widget preset name".to_string()));
    }
    validate_preset_type(widget_type)?;
    let props_bytes = serde_json::to_vec(props)
        .map_err(|_| (StatusCode::BAD_REQUEST, "invalid widget preset properties".to_string()))?;
    if props_bytes.len() > MAX_WIDGET_PRESET_PROPS_BYTES {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "widget preset properties are too large".to_string()));
    }
    Ok(())
}

const MAX_WIDGET_PRESET_ASSETS: usize = 256;

fn validate_widget_preset_asset_count(count: usize) -> Result<(), (StatusCode, String)> {
    if count > MAX_WIDGET_PRESET_ASSETS {
        return Err((StatusCode::BAD_REQUEST, "too many widget preset assets".to_string()));
    }
    Ok(())
}

fn validate_widget_preset_asset(
    kind: &str,
    key: &str,
    url: &str,
) -> Result<(), (StatusCode, String)> {
    if kind.len() > 64 || key.len() > 64 || url.len() > 1_024 {
        return Err((
            StatusCode::BAD_REQUEST,
            "Widget preset asset fields are too large".to_string(),
        ));
    }
    if kind != "weather_icon" {
        return Err((
            StatusCode::BAD_REQUEST,
            "Unsupported widget preset asset kind".to_string(),
        ));
    }
    let code: u16 = key.parse().map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "Weather icon key must be a WMO code".to_string(),
        )
    })?;
    if code > 999 {
        return Err((
            StatusCode::BAD_REQUEST,
            "Weather icon key is out of range".to_string(),
        ));
    }
    if !is_local_upload_url(url) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Weather icon URL must be a local uploaded image/icon".to_string(),
        ));
    }
    Ok(())
}

fn image_extension_from_upload(
    filename: &str,
    data: &[u8],
) -> Result<&'static str, (StatusCode, String)> {
    let ext = StdPath::new(filename)
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if data.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) && ext == "png" {
        return Ok("png");
    }
    if data.starts_with(&[0xff, 0xd8, 0xff]) && matches!(ext.as_str(), "jpg" | "jpeg") {
        return Ok("jpg");
    }
    if (data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) && ext == "gif" {
        return Ok("gif");
    }
    if data.starts_with(b"RIFF") && data.len() >= 12 && &data[8..12] == b"WEBP" && ext == "webp" {
        return Ok("webp");
    }
    Err((
        StatusCode::BAD_REQUEST,
        "Unsupported image type; use png, jpg, gif, or webp".to_string(),
    ))
}

async fn list_files(
    State(state): State<RuntimeState>,
    Path(category): Path<String>,
) -> Result<AxumJson<Vec<FileEntry>>, (StatusCode, String)> {
    const MAX_FILE_LIST_ENTRIES: usize = 10_000;
    let _ = uploads_dir(&category)?;
    let storage = crate::storage::default_storage();
    let store = state.postgres_store();
    let mut entries = Vec::new();
    let mut seen = std::collections::HashSet::new();

    if crate::media_catalog::is_hashed_category(&category) {
        let aliases = store
            .list_media_aliases(&category)
            .await
            .map_err(|_| internal_server_error())?;
        let friendly_stored: std::collections::HashSet<String> = aliases
            .iter()
            .filter(|alias| alias.alias_name != alias.stored_name)
            .map(|alias| alias.stored_name.clone())
            .collect();
        for alias in aliases {
            if alias.alias_name == alias.stored_name && friendly_stored.contains(&alias.stored_name)
            {
                // Identity aliases exist so hashed URLs resolve; listings keep the familiar alias.
                continue;
            }
            if entries.len() >= MAX_FILE_LIST_ENTRIES {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Too many uploaded files".to_string(),
                ));
            }
            let size = storage
                .stat(&category, &alias.stored_name)
                .map(|stat| stat.size)
                .unwrap_or(0);
            seen.insert(alias.alias_name.clone());
            seen.insert(alias.stored_name.clone());
            let url = format!("/uploads/{}/{}", category, alias.alias_name);
            entries.push(FileEntry {
                name: alias.alias_name,
                url,
                size,
            });
        }
    }

    if storage.category_exists(&category) {
        let mut scanned_entries = 0usize;
        if let Ok(dirents) = storage.scan_category(&category) {
            for entry in dirents {
                scanned_entries = scanned_entries.saturating_add(1);
                if scanned_entries > MAX_FILE_LIST_ENTRIES || entries.len() >= MAX_FILE_LIST_ENTRIES
                {
                    return Err((
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "Too many uploaded files".to_string(),
                    ));
                }
                if !entry.is_file || entry.name.starts_with('.') {
                    continue;
                }
                if seen.contains(&entry.name) {
                    continue;
                }
                if crate::media_catalog::is_hashed_category(&category)
                    && crate::media_catalog::is_hashed_stored_name(&entry.name)
                {
                    continue;
                }
                let url = format!("/uploads/{}/{}", category, entry.name);
                entries.push(FileEntry {
                    name: entry.name,
                    url,
                    size: entry.size,
                });
            }
        }
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(AxumJson(entries))
}

async fn upload_file(
    State(state): State<RuntimeState>,
    Path(category): Path<String>,
    mut multipart: Multipart,
) -> Result<AxumJson<FileEntry>, (StatusCode, String)> {
    let _ = uploads_dir(&category)?;
    let storage = crate::storage::default_storage();
    storage
        .ensure_category(&category)
        .map_err(|_| internal_server_error())?;

    if let Ok(Some(field)) = multipart.next_field().await {
        let filename = field.file_name().unwrap_or("unnamed").to_string();
        let original_name = safe_filename(&filename)?;
        if is_active_upload_name(&original_name) {
            return Err((
                StatusCode::BAD_REQUEST,
                "active-content upload formats are not allowed".to_string(),
            ));
        }
        const MAX_UPLOAD_BYTES: u64 = 1024 * 1024 * 1024;
        let tmp_name = format!(".upload-{}", Uuid::new_v4());
        let mut tmp = storage
            .begin_write(&category, &tmp_name)
            .map_err(|_| internal_server_error())?;
        let mut total = 0u64;
        let mut field = field;
        loop {
            let chunk = match field.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(_) => {
                    tmp.abort();
                    return Err((StatusCode::BAD_REQUEST, "Unable to read upload".to_string()));
                }
            };
            total = total.saturating_add(chunk.len() as u64);
            if total > MAX_UPLOAD_BYTES {
                tmp.abort();
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Upload is too large".to_string(),
                ));
            }
            if tmp.write_chunk(&chunk).is_err() {
                tmp.abort();
                return Err(internal_server_error());
            }
        }
        if tmp.flush_sink().is_err() {
            tmp.abort();
            return Err(internal_server_error());
        }
        if tmp.finish().is_err() {
            let _ = storage.delete(&category, &tmp_name);
            return Err(internal_server_error());
        }

        let store = state.postgres_store();
        let alias_name = if category == "images" || category == "icons" {
            const MAX_IMAGE_UPLOAD_BYTES: usize = 15 * 1024 * 1024;
            if total > MAX_IMAGE_UPLOAD_BYTES as u64 {
                let _ = storage.delete(&category, &tmp_name);
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Image upload is too large".to_string(),
                ));
            }
            let data = match storage.read_bounded(&category, &tmp_name, MAX_IMAGE_UPLOAD_BYTES) {
                Ok(data) => data,
                Err(_) => {
                    let _ = storage.delete(&category, &tmp_name);
                    return Err(internal_server_error());
                }
            };
            let ext = match image_extension_from_upload(&original_name, &data) {
                Ok(ext) => ext,
                Err(error) => {
                    let _ = storage.delete(&category, &tmp_name);
                    return Err(error);
                }
            };
            if storage.delete(&category, &tmp_name).is_err() {
                return Err(internal_server_error());
            }
            let alias_name = format!("{}-{}.{}", Utc::now().timestamp(), Uuid::new_v4(), ext);
            crate::media_catalog::store_hashed_bytes(
                &store,
                &category,
                &alias_name,
                Some(&original_name),
                ext,
                &data,
            )
            .await
            .map_err(|_| internal_server_error())?;
            alias_name
        } else {
            let ext = crate::media_catalog::extension_of(&original_name).to_string();
            crate::media_catalog::store_hashed_temp_file(
                &store,
                &category,
                &tmp_name,
                &original_name,
                Some(&original_name),
                &ext,
            )
            .await
            .map_err(|_| internal_server_error())?;
            original_name
        };

        let url = format!("/uploads/{}/{}", category, alias_name);
        crate::pg_notify::invalidate_all().await;
        return Ok(AxumJson(FileEntry {
            name: alias_name,
            url,
            size: total,
        }));
    }

    Err((StatusCode::BAD_REQUEST, "No file uploaded".to_string()))
}

async fn delete_file(
    State(state): State<RuntimeState>,
    Path((category, name)): Path<(String, String)>,
) -> Result<StatusCode, (StatusCode, String)> {
    let safe_name = safe_filename(&name)?;
    let _ = uploads_dir(&category)?;
    let storage = crate::storage::default_storage();
    let store = state.postgres_store();
    let alias = store
        .media_alias(&category, &safe_name)
        .await
        .map_err(|_| internal_server_error())?;
    if alias.is_none() && !storage.exists(&category, &safe_name) {
        return Err((StatusCode::NOT_FOUND, "File not found".to_string()));
    }
    // Move to trash instead of deleting
    let ts = chrono::Utc::now().format("%Y%m%d_%H%M%S_%f").to_string();
    let ext = std::path::Path::new(&name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    let trash_name = if ext.is_empty() {
        format!("{}_{}", ts, name)
    } else {
        let stem = &name[..name.len() - ext.len() - 1];
        format!("{}_{}.{}", ts, stem, ext)
    };
    crate::media_catalog::trash_alias_or_legacy_file(&store, &category, &safe_name, &trash_name)
        .await
        .map_err(|error| {
            if error == "not found" {
                (StatusCode::NOT_FOUND, "File not found".to_string())
            } else {
                internal_server_error()
            }
        })?;
    crate::pg_notify::invalidate_all().await;
    Ok(StatusCode::NO_CONTENT)
}

// ── Trash handlers ──────────────────────────────────────────────────

#[derive(serde::Serialize)]
struct TrashEntry {
    id: String,
    name: String,
    category: String,
    deleted_at: String,
    size_bytes: u64,
    original_path: String,
}

async fn list_trash(
    State(state): State<RuntimeState>,
) -> Result<Json<Vec<TrashEntry>>, (StatusCode, String)> {
    const MAX_TRASH_ENTRIES: usize = 10_000;
    let storage = crate::storage::default_storage();
    let store = state.postgres_store();
    let mut entries = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let catalog = store
        .list_media_trash()
        .await
        .map_err(|_| internal_server_error())?;
    for item in catalog {
        if entries.len() >= MAX_TRASH_ENTRIES {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                "Too many trash entries".to_string(),
            ));
        }
        let size = storage
            .stat(&item.category, &item.stored_name)
            .map(|stat| stat.size)
            .unwrap_or(0);
        seen.insert(item.trash_id.clone());
        entries.push(TrashEntry {
            id: item.trash_id,
            name: item.original_name.clone(),
            category: item.category.clone(),
            deleted_at: item.deleted_at,
            size_bytes: size,
            original_path: format!("/uploads/{}/{}", item.category, item.original_name),
        });
    }
    if storage.trash_exists() {
        let mut scanned_entries = 0usize;
        for entry in storage.scan_trash_dirents().map_err(|_| internal_server_error())? {
            scanned_entries = scanned_entries.saturating_add(1);
            if scanned_entries > MAX_TRASH_ENTRIES {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Too many trash entries".to_string(),
                ));
            }
            if !entry.is_file || seen.contains(&entry.name) {
                continue;
            }
            let name = entry.name;
            let deleted_at;
            let original_name;
            if name.len() > 15 && name.chars().nth(8) == Some('_') {
                let name_clone = name.clone();
                let ts_str = &name_clone[..15];
                deleted_at = chrono::NaiveDateTime::parse_from_str(ts_str, "%Y%m%d_%H%M%S")
                    .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
                    .unwrap_or_else(|_| ts_str.to_string());
                original_name = if name_clone.len() > 16 { name_clone[16..].to_string() } else { name_clone.clone() };
            } else {
                deleted_at = "unknown".to_string();
                original_name = name.clone();
            }
            let size = entry.size;
            let category: &'static str = if original_name.ends_with(".mp4") || original_name.ends_with(".webm") || original_name.ends_with(".mov") {
                "videos"
            } else if original_name.ends_with(".png") || original_name.ends_with(".jpg") || original_name.ends_with(".jpeg") || original_name.ends_with(".gif") || original_name.ends_with(".webp") {
                "images"
            } else if original_name.ends_with(".ttf") || original_name.ends_with(".otf") || original_name.ends_with(".woff") || original_name.ends_with(".woff2") {
                "fonts"
            } else {
                "other"
            };
            let cat_owned = category.to_string();
            entries.push(TrashEntry {
                id: name.clone(),
                name: original_name.clone(),
                category: cat_owned.clone(),
                deleted_at,
                size_bytes: size,
                original_path: format!("/uploads/{}/{}", cat_owned, original_name.clone()),
            });
        }
    }
    entries.sort_by(|a, b| b.deleted_at.cmp(&a.deleted_at));
    Ok(Json(entries))
}

async fn restore_trash(
    State(state): State<RuntimeState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if id.is_empty()
        || id.len() > MAX_UPLOAD_FILENAME_BYTES
        || id.contains("..")
        || StdPath::new(&id).file_name().and_then(|name| name.to_str()) != Some(id.as_str())
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid trash entry".to_string()));
    }
    let store = state.postgres_store();
    if let Some((category, original_name)) = crate::media_catalog::restore_catalog_trash(&store, &id)
        .await
        .map_err(|_| internal_server_error())?
    {
        let restored_json = serde_json::json!({"restored": true, "name": original_name, "category": category});
        return Ok(Json(restored_json));
    }
    let storage = crate::storage::default_storage();
    if !storage.trash_entry_exists(&id) {
        return Err((StatusCode::NOT_FOUND, "File not found in trash".to_string()));
    }
    let original_name = id
        .splitn(4, '_')
        .nth(3)
        .unwrap_or(&id)
        .to_string();
    let original_name = safe_filename(&original_name)?;
    let category = if original_name.ends_with(".mp4") || original_name.ends_with(".webm") || original_name.ends_with(".mov") {
        "videos"
    } else if original_name.ends_with(".png") || original_name.ends_with(".jpg") || original_name.ends_with(".jpeg") || original_name.ends_with(".gif") || original_name.ends_with(".webp") {
        "images"
    } else if original_name.ends_with(".ttf") || original_name.ends_with(".otf") || original_name.ends_with(".woff") || original_name.ends_with(".woff2") {
        "fonts"
    } else {
        "other"
    };
    storage
        .restore_from_trash(&id, category, &original_name)
        .map_err(|_| internal_server_error())?;
    crate::pg_notify::invalidate_all().await;
    let restored_json = serde_json::json!({"restored": true, "name": original_name.clone(), "category": category});
    Ok(Json(restored_json))
}

// ── Font handlers ───────────────────────
//
// Google Fonts catalog + download. The catalog is a public
// metadata API (no key) cached in-process for 24h. Downloads
// return a zip of woff2/ttf/woff/eot/svg duplicates per
// weight; we extract only the woff2 files into uploads/fonts/.
//
async fn fonts_catalog_handler() -> Result<AxumJson<Vec<crate::fonts::FontCatalogEntry>>, (StatusCode, String)> {
    let entries = crate::fonts::get_cached_catalog().await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(entries))
}

async fn fonts_installed_handler() -> Result<AxumJson<Vec<crate::fonts::InstalledFont>>, (StatusCode, String)> {
    let entries = crate::fonts::list_installed()
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(entries))
}

#[derive(serde::Deserialize)]
struct FontDownloadRequest {
    family: String,
    #[serde(default)]
    weights: Vec<u32>,
}

const MAX_FONT_DOWNLOAD_WEIGHTS: usize = 64;

fn validate_font_download_request(req: &FontDownloadRequest) -> Result<(), (StatusCode, String)> {
    if req.family.trim().is_empty()
        || req.family.len() > 256
        || req.weights.len() > MAX_FONT_DOWNLOAD_WEIGHTS
        || req.weights.iter().any(|weight| *weight == 0 || *weight > 1_000)
    {
        return Err((StatusCode::BAD_REQUEST, "invalid font download request".to_string()));
    }
    Ok(())
}

async fn fonts_download_handler(
    AxumJson(req): AxumJson<FontDownloadRequest>,
) -> Result<AxumJson<Vec<crate::fonts::InstalledFont>>, (StatusCode, String)> {
    validate_font_download_request(&req)?;
    let weights = if req.weights.is_empty() { vec![400, 700] } else { req.weights };
    let installed = crate::fonts::download_family(&req.family, &weights).await
        .map_err(|_| (StatusCode::BAD_GATEWAY, "Font download unavailable".to_string()))?;
    Ok(AxumJson(installed))
}

async fn fonts_delete_handler(
    Path(filename): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::fonts::delete_font(&filename)
        .map_err(|_| internal_server_error())?;
    Ok(StatusCode::NO_CONTENT)
}

// GET /api/fonts/preview-status?families=roboto,lato,open-sans
//
// Returns `{ "<family>": "<url>" }` for every family that already
// has a cached preview woff2. Uncached families are omitted; the
// picker falls back to sans-serif for those. The endpoint is
// public (no auth) because the font picker iframe is unauthenticated
// and the URLs it returns are same-origin.
const MAX_PREVIEW_STATUS_FAMILIES: usize = 4096;

#[derive(serde::Serialize)]
struct PreviewStatusResponse {
    /// Cached family -> preview woff2 URL.
    cached: std::collections::HashMap<String, String>,
    /// How many families are in the cache right now (for the
    /// progress indicator in the picker).
    total_cached: usize,
    /// Total on-disk size of the cache in bytes.
    cache_bytes: u64,
}

async fn fonts_preview_status_handler(
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Result<AxumJson<PreviewStatusResponse>, (StatusCode, String)> {
    let families: Vec<String> = params
        .get("families")
        .map(|s| {
            s.split(',')
                .map(|p| p.trim().to_string())
                .take(MAX_PREVIEW_STATUS_FAMILIES)
                .collect()
        })
        .unwrap_or_default();
    let pairs = crate::fonts::preview_status(&families);
    let mut cached_map: std::collections::HashMap<String, String> =
        std::collections::HashMap::with_capacity(pairs.len());
    for (k, v) in pairs {
        cached_map.insert(k, v);
    }
    let (total_cached, cache_bytes) = crate::fonts::preview_cache_stats();
    Ok(AxumJson(PreviewStatusResponse {
        cached: cached_map,
        total_cached,
        cache_bytes,
    }))
}

/// Response for `/api/fonts/full-preview-css`.
#[derive(serde::Serialize)]
struct FullPreviewCssResponse {
    /// The Google Fonts CSS with src: url(...) rewritten to point
    /// at our local server. Empty string if the family isn't cached
    /// comprehensively.
    css: String,
    /// List of subset names that have files on disk. Useful for
    /// the runtime to know which subsets it can rely on.
    subsets: Vec<String>,
    /// The base URL (host:port) so the client can reconstruct
    /// absolute URLs if needed. Most callers can use the relative
    /// paths in `css` directly.
    base_url: String,
}

/// Return the full Google Fonts CSS for a family with all
/// src: url(...) values rewritten to point at our local server.
///
/// Query params:
///   family  - family id (lowercase slug, e.g. "roboto", "open-sans")
///   weight  - numeric weight (100..900, default 400)
///
/// Returns 404 if no subsets are cached for that family. The
/// runtime uses this to inject @font-face for installed fonts
/// that may contain non-Latin characters (e.g. Cyrillic widget
/// text in a Roboto-styled text widget).
async fn fonts_full_preview_css_handler(
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Result<AxumJson<FullPreviewCssResponse>, (StatusCode, String)> {
    let family_id = params
        .get("family")
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "missing family".to_string()))?;
    let weight: u32 = params
        .get("weight")
        .and_then(|w| w.parse().ok())
        .unwrap_or(400);
    let subsets = crate::fonts::list_cached_subsets(family_id, weight);
    if subsets.is_empty() {
        return Err((
            StatusCode::NOT_FOUND,
            format!("no cached subsets for {} {}", family_id, weight),
        ));
    }
    // Build a CSS string with one @font-face per cached subset.
    // The browser uses unicode-range to pick the right subset
    // automatically, so we don't need to know which subset the
    // widget text will use.
    let mut css = String::new();
    for subset in &subsets {
        let url = crate::fonts::preview_subset_url(family_id, weight, subset);
        // The picker will inject this CSS as a <style> block. We
        // use the family id as the font-family name (matching
        // what the picker stores as the cssValue).
        css.push_str(&format!(
            "@font-face{{font-family:'{}';font-style:normal;font-weight:{};src:url('{}') format('woff2');font-display:swap;}}\n",
            family_id, weight, url
        ));
    }
    Ok(AxumJson(FullPreviewCssResponse {
        css,
        subsets,
        base_url: String::new(),
    }))
}


// ── Schedule handlers ───────────────────────────────────────

fn schedule_time_minutes(value: &str) -> Option<i32> {
    use chrono::Timelike;
    chrono::NaiveTime::parse_from_str(value, "%H:%M")
        .ok()
        .map(|time| (time.hour() * 60 + time.minute()) as i32)
}

fn validate_schedule_entry(entry: &ScheduleEntry) -> Result<(), (StatusCode, String)> {
    let bad = |message: &'static str| (StatusCode::BAD_REQUEST, message.to_string());
    if entry.id.len() > 128
        || entry.created_at.len() > 64
        || entry.display.len() > 256
        || entry.layout_id.len() > 128
        || entry.layout_set_id.as_deref().is_some_and(|value| value.len() > 128)
        || entry.target_client.as_deref().is_some_and(|value| value.len() > 128)
        || (entry.action == "switch_layout" && entry.display.trim().is_empty())
    {
        return Err(bad("Invalid schedule display"));
    }
    if entry.day_of_week != crate::schedule::DAY_EVERY
        && (entry.day_of_week < 0 || entry.day_of_week > 127)
    {
        return Err(bad("Invalid schedule day mask"));
    }
    for value in [&entry.start_time, &entry.end_time] {
        if chrono::NaiveTime::parse_from_str(value, "%H:%M").is_err() {
            return Err(bad("Schedule times must use HH:MM format"));
        }
    }
    if !entry.day_windows.is_empty() {
        const MINUTES_PER_DAY: i32 = 24 * 60;
        const MINUTES_PER_WEEK: i32 = 7 * MINUTES_PER_DAY;
        let mut seen = [false; 7];
        let mut mask = 0i32;
        let mut first_active: Option<(String, String, String, String)> = None;
        let mut active_ranges = Vec::new();
        for window in &entry.day_windows {
            if !(0..=6).contains(&window.day) || seen[window.day as usize] {
                return Err(bad("Schedule day windows must contain each day exactly once"));
            }
            seen[window.day as usize] = true;
            for value in [&window.start_time, &window.end_time] {
                if schedule_time_minutes(value).is_none() {
                    return Err(bad("Schedule day window times must use HH:MM format"));
                }
            }
            let intervals = window.effective_intervals();
            if intervals.len() > 24 {
                return Err(bad("Schedule days cannot contain more than 24 intervals"));
            }
            if window.enabled {
                if intervals.is_empty() {
                    return Err(bad("Enabled schedule days require at least one time window"));
                }
                if window.start_time != intervals[0].start_time || window.end_time != intervals[0].end_time {
                    return Err(bad("Legacy schedule day times must match the first interval on that day"));
                }
                mask |= 1 << window.day;
                if first_active.is_none() {
                    let first = &intervals[0];
                    first_active = Some((
                        window.start_time.clone(),
                        window.end_time.clone(),
                        first.start_time.clone(),
                        first.end_time.clone(),
                    ));
                }
            }
            for interval in intervals {
                let Some(start) = schedule_time_minutes(&interval.start_time) else {
                    return Err(bad("Schedule interval times must use HH:MM format"));
                };
                let Some(end) = schedule_time_minutes(&interval.end_time) else {
                    return Err(bad("Schedule interval times must use HH:MM format"));
                };
                if window.enabled {
                    if start == end {
                        return Err(bad("Enabled schedule intervals must have different start and end times"));
                    }
                    let absolute_start = window.day * MINUTES_PER_DAY + start;
                    let absolute_end = window.day * MINUTES_PER_DAY
                        + end
                        + if end < start { MINUTES_PER_DAY } else { 0 };
                    active_ranges.push((absolute_start, absolute_end));
                }
            }
        }
        if !seen.iter().all(|day| *day) || mask == 0 || mask != entry.day_of_week {
            return Err(bad("Schedule day windows must agree with the day mask and enable at least one day"));
        }
        let Some((legacy_start, legacy_end, first_start, first_end)) = first_active else { return Err(bad("Schedule day windows must enable at least one day")); };
        if first_start != entry.start_time || first_end != entry.end_time
            || legacy_start != entry.start_time || legacy_end != entry.end_time
        {
            return Err(bad("Legacy schedule times must match the first interval on the first enabled day"));
        }
        for left in 0..active_ranges.len() {
            for right in (left + 1)..active_ranges.len() {
                let (left_start, left_end) = active_ranges[left];
                let (right_start, right_end) = active_ranges[right];
                let overlaps = [-MINUTES_PER_WEEK, 0, MINUTES_PER_WEEK].into_iter().any(|shift| {
                    left_start < right_end + shift && right_start + shift < left_end
                });
                if overlaps {
                    return Err(bad("Schedule intervals on the same or adjacent days cannot overlap"));
                }
            }
        }
    }
    match entry.action.as_str() {
        "switch_layout" => {
            let has_layout = !entry.layout_id.trim().is_empty();
            let has_set = entry
                .layout_set_id
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty());
            if has_layout == has_set {
                return Err(bad("A schedule must select exactly one layout or layout set"));
            }
        }
        "power_on" | "power_off" | "display_sleep" => {
            if entry
                .target_client
                .as_deref()
                .is_none_or(|value| value.trim().is_empty())
            {
                return Err(bad("Power schedules require a target client"));
            }
            if let Some(state) = entry.power_state.as_deref() {
                let valid = match entry.action.as_str() {
                    "display_sleep" => state == "sleep",
                    "power_on" | "power_off" => state == "on" || state == "off",
                    _ => false,
                };
                if !valid {
                    return Err(bad("Invalid power state"));
                }
            }
        }
        "display_settings" => {
            if entry
                .target_client
                .as_deref()
                .is_none_or(|value| value.trim().is_empty())
            {
                return Err(bad("Display settings schedules require a target client"));
            }
            if entry.control_method.as_deref() != Some("ddc") {
                return Err(bad("Display settings schedules require DDC/CI control"));
            }
            if entry.brightness.is_none() && entry.contrast.is_none() {
                return Err(bad("Display settings schedules require brightness or contrast"));
            }
            if entry.brightness.is_some_and(|value| !(0..=100).contains(&value))
                || entry.contrast.is_some_and(|value| !(0..=100).contains(&value))
            {
                return Err(bad("Display settings values must be between 0 and 100"));
            }
        }
        _ => return Err(bad("Invalid schedule action")),
    }
    match entry.end_action.as_str() {
        "none" => {}
        "power_on" => {
            if !matches!(entry.action.as_str(), "power_off" | "display_sleep") {
                return Err(bad("Schedule end power-on requires a power-off or sleep start action"));
            }
            if entry
                .target_client
                .as_deref()
                .is_none_or(|value| value.trim().is_empty())
            {
                return Err(bad("Schedule end power-on requires a target client"));
            }
        }
        _ => return Err(bad("Invalid schedule end action")),
    }
    if let Some(method) = entry.control_method.as_deref() {
        if !matches!(method, "auto" | "ddc" | "cec" | "dpms" | "ir") {
            return Err(bad("Invalid schedule control method"));
        }
    }
    if entry.display_index.is_some_and(|index| !(0..=63).contains(&index)) {
        return Err(bad("Invalid schedule display index"));
    }
    Ok(())
}

const MAX_LAYOUT_SET_ITEMS: usize = 256;

fn validate_layout_set_item_count(count: usize) -> Result<(), StatusCode> {
    if count > MAX_LAYOUT_SET_ITEMS {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}

fn validate_layout_set_values(set: &LayoutSetWithItems) -> Result<(), StatusCode> {
    if set.id.trim().is_empty() || set.id.len() > 128 || set.name.trim().is_empty() || set.name.len() > 256 {
        return Err(StatusCode::BAD_REQUEST);
    }
    if set.dwell_secs == 0 || set.dwell_secs > 86_400 || set.items.len() > MAX_LAYOUT_SET_ITEMS {
        return Err(StatusCode::BAD_REQUEST);
    }
    for item in &set.items {
        if item.layout_id.trim().is_empty()
            || item.layout_id.len() > 128
            || item.interval_secs.is_some_and(|seconds| seconds == 0 || seconds > 86_400)
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        if crate::content_expiry::normalize_window(
            item.publish_at.as_deref(),
            item.expires_at.as_deref(),
        )
        .is_err()
        {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    Ok(())
}

async fn list_schedules(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
) -> Result<AxumJson<Vec<ScheduleEntry>>, (StatusCode, String)> {
    let filter = crate::scope::filter_from_principal(
        &repository,
        principal.as_ref().map(|Extension(p)| p),
    )
    .await?;
    let entries = repository
        .list_schedules()
        .await
        .map_err(|_| internal_server_error())?;
    if filter.is_unrestricted() {
        return Ok(AxumJson(entries));
    }
    let mut visible = Vec::new();
    for entry in entries {
        if crate::scope::schedule_entry_in_scope(&repository, &filter, &entry).await? {
            visible.push(entry);
        }
    }
    Ok(AxumJson(visible))
}

fn validate_schedule_id(id: &str) -> Result<(), (StatusCode, String)> {
    if id.trim().is_empty() || id.len() > 128 {
        return Err((StatusCode::BAD_REQUEST, "Invalid schedule identifier".to_string()));
    }
    Ok(())
}

async fn validate_schedule_references(
    repository: &ClientRepository,
    entry: &ScheduleEntry,
) -> Result<(), (StatusCode, String)> {
    if entry.action != "switch_layout" {
        return Ok(());
    }
    if !entry.layout_id.trim().is_empty() {
        let layout = repository
            .get_layout(&entry.layout_id)
            .await
            .map_err(|_| internal_server_error())?;
        match layout {
            Some(layout) if layout_kind_is_label(&layout.kind) => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "Label templates cannot be assigned to displays or schedules".to_string(),
                ));
            }
            Some(_) => {}
            None => {
                return Err((StatusCode::BAD_REQUEST, "Scheduled layout does not exist".to_string()));
            }
        }
    } else if let Some(layout_set_id) = entry.layout_set_id.as_deref() {
        let exists = repository
            .get_layout_set(layout_set_id)
            .await
            .map_err(|_| internal_server_error())?
            .is_some();
        if !exists {
            return Err((StatusCode::BAD_REQUEST, "Scheduled layout set does not exist".to_string()));
        }
    }
    Ok(())
}

async fn create_schedule(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    AxumJson(mut entry): AxumJson<ScheduleEntry>,
) -> Result<AxumJson<ScheduleEntry>, (StatusCode, String)> {
    let filter = crate::scope::filter_from_principal(
        &repository,
        principal.as_ref().map(|Extension(p)| p),
    )
    .await?;
    if !crate::scope::schedule_entry_in_scope(&repository, &filter, &entry).await? {
        return Err(crate::scope::deny_out_of_scope());
    }
    if entry.id.is_empty() {
        entry.id = Uuid::new_v4().to_string();
    }
    if entry.created_at.is_empty() {
        entry.created_at = chrono::Utc::now().to_rfc3339();
    }
    validate_schedule_entry(&entry)?;
    validate_schedule_references(&repository, &entry).await?;
    repository
        .create_schedule(&entry)
        .await
        .map_err(|_| internal_server_error())?;
    crate::pg_notify::invalidate_all().await;
    Ok(AxumJson(entry))
}

async fn get_schedule(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    Path(id): Path<String>,
) -> Result<AxumJson<ScheduleEntry>, (StatusCode, String)> {
    validate_schedule_id(&id)?;
    let entry = repository
        .get_schedule(&id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "Schedule not found".to_string()))?;
    let filter = crate::scope::filter_from_principal(
        &repository,
        principal.as_ref().map(|Extension(p)| p),
    )
    .await?;
    if !crate::scope::schedule_entry_in_scope(&repository, &filter, &entry).await? {
        return Err(crate::scope::deny_out_of_scope());
    }
    Ok(AxumJson(entry))
}

async fn update_schedule(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    Path(id): Path<String>,
    AxumJson(mut entry): AxumJson<ScheduleEntry>,
) -> Result<AxumJson<ScheduleEntry>, (StatusCode, String)> {
    entry.id = id.clone();
    let filter = crate::scope::filter_from_principal(
        &repository,
        principal.as_ref().map(|Extension(p)| p),
    )
    .await?;
    if let Ok(Some(existing)) = repository.get_schedule(&id).await {
        if !crate::scope::schedule_entry_in_scope(&repository, &filter, &existing).await? {
            return Err(crate::scope::deny_out_of_scope());
        }
    }
    if !crate::scope::schedule_entry_in_scope(&repository, &filter, &entry).await? {
        return Err(crate::scope::deny_out_of_scope());
    }
    validate_schedule_entry(&entry)?;
    validate_schedule_references(&repository, &entry).await?;
    repository
        .update_schedule(&entry)
        .await
        .map_err(|_| internal_server_error())?;
    crate::pg_notify::invalidate_all().await;
    Ok(AxumJson(entry))
}

async fn delete_schedule(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    validate_schedule_id(&id)?;
    let filter = crate::scope::filter_from_principal(
        &repository,
        principal.as_ref().map(|Extension(p)| p),
    )
    .await?;
    if let Ok(Some(existing)) = repository.get_schedule(&id).await {
        if !crate::scope::schedule_entry_in_scope(&repository, &filter, &existing).await? {
            return Err(crate::scope::deny_out_of_scope());
        }
    }
    repository
        .delete_schedule(&id)
        .await
        .map_err(|_| internal_server_error())?;
    crate::pg_notify::invalidate_all().await;
    Ok(StatusCode::NO_CONTENT)
}
// ── Layout Set handlers ─────────────────────────────────────

fn validate_layout_set_id(id: &str) -> Result<(), StatusCode> {
    if id.trim().is_empty() || id.len() > 128 {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}

async fn list_layout_sets(
    State(repository): State<ClientRepository>,
) -> Result<Json<Vec<LayoutSetSummary>>, StatusCode> {
    repository
        .list_layout_sets()
        .await
        .map(Json)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

async fn create_layout_set(
    State(repository): State<ClientRepository>,
    Json(payload): Json<CreateLayoutSet>,
) -> Result<Json<LayoutSetWithItems>, StatusCode> {
    validate_layout_set_item_count(payload.items.len())?;
    let now = chrono::Utc::now().to_rfc3339();
    let items: Vec<LayoutSetEntry> = payload
        .items
        .into_iter()
        .map(|li| {
            let (publish_at, expires_at) =
                normalize_entry_expiry(li.publish_at.as_deref(), li.expires_at.as_deref())?;
            Ok(LayoutSetEntry {
                id: uuid::Uuid::new_v4().to_string(),
                layout_set_id: payload.id.clone(),
                layout_id: li.layout_id,
                position: li.position,
                interval_secs: li.interval_secs,
                transition: None,
                publish_at,
                expires_at,
            })
        })
        .collect::<Result<Vec<_>, StatusCode>>()?;
    let set = LayoutSetWithItems {
        id: payload.id.clone(),
        name: payload.name.clone(),
        shuffle: payload.shuffle,
        dwell_secs: payload.dwell_secs,
        created_at: now.clone(),
        updated_at: now,
        items,
    };
    validate_layout_set_values(&set)?;
    reject_label_layout_ids(&repository, &layout_set_item_ids(&set.items))
        .await
        .map_err(|(status, _)| status)?;
    repository
        .create_layout_set(&set)
        .await
        .map_err(|e| {
            eprintln!("create_layout_set error: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    crate::pg_notify::invalidate_all().await;
    match repository.get_layout_set(&payload.id).await {
        Ok(Some(s)) => Ok(Json(s)),
        Ok(None) => Err(StatusCode::INTERNAL_SERVER_ERROR),
        Err(e) => {
            eprintln!("get_layout_set error: {e}");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn get_layout_set(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<Json<LayoutSetWithItems>, StatusCode> {
    validate_layout_set_id(&id)?;
    match repository.get_layout_set(&id).await {
        Ok(Some(s)) => Ok(Json(s)),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(e) => {
            eprintln!("get_layout_set error: {e}");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn update_layout_set(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    Json(payload): Json<UpdateLayoutSet>,
) -> Result<Json<LayoutSetWithItems>, StatusCode> {
    validate_layout_set_id(&id)?;
    let existing = match repository.get_layout_set(&id).await {
        Ok(Some(s)) => s,
        Ok(None) => return Err(StatusCode::NOT_FOUND),
        Err(e) => {
            eprintln!("get_layout_set error: {e}");
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let updated = payload.apply_to(existing);
    validate_layout_set_values(&updated)?;
    reject_label_layout_ids(&repository, &layout_set_item_ids(&updated.items))
        .await
        .map_err(|(status, _)| status)?;
    repository
        .update_layout_set(&updated)
        .await
        .map_err(|e| {
            eprintln!("update_layout_set error: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    crate::pg_notify::invalidate_all().await;
    match repository.get_layout_set(&id).await {
        Ok(Some(s)) => Ok(Json(s)),
        Ok(None) => Err(StatusCode::INTERNAL_SERVER_ERROR),
        Err(e) => {
            eprintln!("get_layout_set error: {e}");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn delete_layout_set(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> StatusCode {
    if validate_layout_set_id(&id).is_err() {
        return StatusCode::BAD_REQUEST;
    }
    if repository.delete_layout_set(&id).await.is_ok() {
        crate::pg_notify::invalidate_all().await;
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn replace_layout_set_entries(
    State(repository): State<ClientRepository>,
    Path(layout_set_id): Path<String>,
    Json(entries): Json<Vec<CreateLayoutSetItem>>,
) -> Result<Json<LayoutSetWithItems>, StatusCode> {
    validate_layout_set_id(&layout_set_id)?;
    validate_layout_set_item_count(entries.len())?;
    let entries: Vec<LayoutSetEntry> = entries
        .into_iter()
        .map(|e| {
            if e.layout_id.trim().is_empty()
                || e.layout_id.len() > 128
                || e.interval_secs.is_some_and(|seconds| seconds == 0 || seconds > 86_400)
            {
                return Err(StatusCode::BAD_REQUEST);
            }
            let (publish_at, expires_at) =
                normalize_entry_expiry(e.publish_at.as_deref(), e.expires_at.as_deref())?;
            Ok(LayoutSetEntry {
            id: uuid::Uuid::new_v4().to_string(),
            layout_set_id: layout_set_id.clone(),
            layout_id: e.layout_id,
            position: e.position,
            interval_secs: e.interval_secs,
            transition: None,
            publish_at,
            expires_at,
            })
        })
        .collect::<Result<_, _>>()?;
    reject_label_layout_ids(&repository, &layout_set_item_ids(&entries))
    .await
    .map_err(|(status, _)| status)?;
    repository
        .replace_layout_set_entries(&layout_set_id, entries)
        .await
        .map_err(|e| {
            eprintln!("replace_layout_set_entries error: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    crate::pg_notify::invalidate_all().await;
    match repository.get_layout_set(&layout_set_id).await {
        Ok(Some(s)) => Ok(Json(s)),
        Ok(None) => Err(StatusCode::INTERNAL_SERVER_ERROR),
        Err(e) => {
            eprintln!("get_layout_set error: {e}");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

// ── Widget Preset handlers ──────────────────────────────────

#[derive(serde::Deserialize)]
struct CreateWidgetPresetBody {
    name: String,
    widget_type: String,
    props: serde_json::Value,
}

#[derive(serde::Deserialize)]
struct UpdateWidgetPresetBody {
    name: String,
    widget_type: String,
    props: serde_json::Value,
}

#[derive(serde::Deserialize)]
struct WidgetPresetAssetBody {
    kind: String,
    key: String,
    url: String,
}

async fn list_widget_presets(
    State(repository): State<ClientRepository>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Result<AxumJson<Vec<WidgetPresetMeta>>, (StatusCode, String)> {
    let widget_type = params.get("widget_type").map(|s| s.as_str());
    if let Some(widget_type) = widget_type {
        validate_preset_type(widget_type)?;
    }
    repository
        .list_widget_presets(widget_type)
        .await
        .map(AxumJson)
        .map_err(|_| internal_server_error())
}

async fn get_widget_preset(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<AxumJson<WidgetPreset>, (StatusCode, String)> {
    validate_widget_preset_id(&id)?;
    repository
        .get_widget_preset(&id)
        .await
        .map_err(|_| internal_server_error())?
        .map(AxumJson)
        .ok_or((StatusCode::NOT_FOUND, "Widget preset not found".to_string()))
}

async fn create_widget_preset(
    State(repository): State<ClientRepository>,
    Json(body): Json<CreateWidgetPresetBody>,
) -> Result<AxumJson<WidgetPreset>, (StatusCode, String)> {
    validate_widget_preset_fields(&body.name, &body.widget_type, &body.props)?;
    let id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let props_json = serde_json::to_string(&body.props).unwrap_or_else(|_| "{}".to_string());
    repository
        .create_widget_preset(&id, &body.name, &body.widget_type, &props_json, &now)
        .await
        .map_err(|_| internal_server_error())?;
    repository
        .get_widget_preset(&id)
        .await
        .map_err(|_| internal_server_error())?
        .map(AxumJson)
        .ok_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to load created preset".to_string(),
        ))
}

async fn update_widget_preset(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    Json(body): Json<UpdateWidgetPresetBody>,
) -> Result<StatusCode, (StatusCode, String)> {
    validate_widget_preset_id(&id)?;
    validate_widget_preset_fields(&body.name, &body.widget_type, &body.props)?;
    let now = chrono::Utc::now().to_rfc3339();
    let props_json = serde_json::to_string(&body.props).unwrap_or_else(|_| "{}".to_string());
    repository
        .update_widget_preset(&id, &body.name, &body.widget_type, &props_json, &now)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_widget_preset(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    validate_widget_preset_id(&id)?;
    repository
        .delete_widget_preset(&id)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(StatusCode::NO_CONTENT)
}

async fn add_widget_preset_asset(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    Json(body): Json<WidgetPresetAssetBody>,
) -> Result<AxumJson<WidgetPresetAsset>, (StatusCode, String)> {
    validate_widget_preset_id(&id)?;
    validate_widget_preset_asset(&body.kind, &body.key, &body.url)?;
    let asset = WidgetPresetAsset {
        id: uuid::Uuid::new_v4().to_string(),
        preset_id: id,
        kind: body.kind,
        key: body.key,
        url: body.url,
    };
    repository
        .upsert_widget_preset_asset(&asset)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(asset))
}

async fn remove_widget_preset_asset(
    State(repository): State<ClientRepository>,
    Path((preset_id, asset_id)): Path<(String, String)>,
) -> Result<StatusCode, (StatusCode, String)> {
    validate_widget_preset_id(&preset_id)?;
    validate_widget_preset_id(&asset_id)?;
    let deleted = repository
        .delete_widget_preset_asset(&preset_id, &asset_id)
        .await
        .map_err(|_| internal_server_error())?;
    if !deleted {
        log::debug!(
            "widget preset asset delete requested for missing asset preset={} asset={}",
            preset_id,
            asset_id
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn export_widget_preset(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<
    (
        [(axum::http::header::HeaderName, axum::http::HeaderValue); 1],
        String,
    ),
    (StatusCode, String),
> {
    validate_widget_preset_id(&id)?;
    let preset = repository
        .get_widget_preset(&id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "Widget preset not found".to_string()))?;
    let props =
        normalize_widget_preset_props(Some(serde_json::Value::String(preset.props_json.clone())))?;
    let export_assets = widget_preset_assets_from_export(
        Some(
            serde_json::to_value(&preset.assets)
                .map_err(|_| internal_server_error())?,
        ),
        &props,
    );
    let preset_export = serde_json::json!({
        "name": preset.name,
        "widget_type": preset.widget_type,
        "props": props,
        "assets": export_assets,
    });
    let export = serde_json::json!({
        "version": 1,
        "kind": "widget_preset",
        "preset": preset_export,
    });
    let filename = format!(
        "attachment; filename=\"{}-{}.widget-preset.json\"",
        sanitized_download_stem(&preset.widget_type),
        sanitized_download_stem(&preset.name)
    );
    let disposition = axum::http::HeaderValue::from_str(&filename)
        .map_err(|_| internal_server_error())?;
    let header = [(axum::http::header::CONTENT_DISPOSITION, disposition)];
    let body = serde_json::to_string_pretty(&export).unwrap_or_else(|_| "{}".to_string());
    Ok((header, body))
}

fn normalize_widget_preset_props(
    value: Option<serde_json::Value>,
) -> Result<serde_json::Value, (StatusCode, String)> {
    let raw = value.unwrap_or_else(|| serde_json::json!({}));
    let parsed = match raw {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                serde_json::json!({})
            } else {
                serde_json::from_str::<serde_json::Value>(trimmed).map_err(|_| {
                    (
                        StatusCode::BAD_REQUEST,
                        "Invalid widget preset props_json".to_string(),
                    )
                })?
            }
        }
        other => other,
    };
    if parsed.is_object() {
        Ok(parsed)
    } else {
        Err((
            StatusCode::BAD_REQUEST,
            "Widget preset props must be a JSON object".to_string(),
        ))
    }
}

fn widget_preset_assets_from_export(
    assets_value: Option<serde_json::Value>,
    props: &serde_json::Value,
) -> serde_json::Value {
    let mut out = Vec::new();
    if let Some(serde_json::Value::Array(arr)) = assets_value {
        out.extend(arr.into_iter().filter(|a| {
            a.get("kind").and_then(|v| v.as_str()).is_some()
                && a.get("key").and_then(|v| v.as_str()).is_some()
                && a.get("url").and_then(|v| v.as_str()).is_some()
        }));
    }
    // If the export did not carry asset rows, synthesize them from props.custom_icons.
    // The editor and DB use asset rows as the source of truth for custom weather icons.
    if out.is_empty() {
        if let Some(custom_icons) = props.get("custom_icons").and_then(|v| v.as_object()) {
            for (key, url) in custom_icons {
                if let Some(url) = url.as_str() {
                    if !key.trim().is_empty() && !url.trim().is_empty() {
                        out.push(serde_json::json!({
                            "kind": "weather_icon",
                            "key": key,
                            "url": url,
                        }));
                    }
                }
            }
        }
    }
    serde_json::Value::Array(out)
}

#[derive(serde::Deserialize)]
#[allow(dead_code)]
struct ImportWidgetPresetBody {
    /// The full export JSON OR just the inner preset object.
    #[serde(default)]
    preset: Option<serde_json::Value>,
    /// Or a flat form: { name, widget_type, props, assets }.
    name: Option<String>,
    widget_type: Option<String>,
    props: Option<serde_json::Value>,
    assets: Option<Vec<WidgetPresetAsset>>,
}

async fn import_widget_preset(
    State(repository): State<ClientRepository>,
    Json(body): Json<serde_json::Value>,
) -> Result<AxumJson<WidgetPreset>, (StatusCode, String)> {
    // Accept either { kind: "widget_preset", preset: {...} } or a flat preset object.
    let preset_obj = if let Some(p) = body.get("preset") {
        p.clone()
    } else {
        body.clone()
    };
    let name = preset_obj
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("Imported")
        .to_string();
    let widget_type = preset_obj
        .get("widget_type")
        .and_then(|v| v.as_str())
        .unwrap_or("text")
        .to_string();
    let props = normalize_widget_preset_props(
        preset_obj
            .get("props")
            .cloned()
            .or_else(|| preset_obj.get("props_json").cloned()),
    )?;
    validate_widget_preset_fields(&name, &widget_type, &props)?;
    let assets = widget_preset_assets_from_export(preset_obj.get("assets").cloned(), &props);
    validate_widget_preset_asset_count(assets.as_array().map_or(0, Vec::len))?;
    if let Some(arr) = assets.as_array() {
        for asset in arr {
            let kind = asset
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("weather_icon");
            let key = asset
                .get("key")
                .and_then(|v| v.as_str())
                .unwrap_or("0");
            let url = asset
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            validate_widget_preset_asset(kind, key, url)?;
        }
    }

    let id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let props_json = serde_json::to_string(&props).unwrap_or_else(|_| "{}".to_string());
    repository
        .create_widget_preset(&id, &name, &widget_type, &props_json, &now)
        .await
        .map_err(|_| internal_server_error())?;
    if let Some(arr) = assets.as_array() {
        for asset in arr {
            let kind = asset
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("weather_icon")
                .to_string();
            let key = asset
                .get("key")
                .and_then(|v| v.as_str())
                .unwrap_or("0")
                .to_string();
            let url = asset
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            validate_widget_preset_asset(&kind, &key, &url)?;
            let asset_id = uuid::Uuid::new_v4().to_string();
            repository
                .upsert_widget_preset_asset(&WidgetPresetAsset {
                    id: asset_id,
                    preset_id: id.clone(),
                    kind,
                    key,
                    url,
                })
                .await
                .map_err(|_| internal_server_error())?;
        }
    }
    repository
        .get_widget_preset(&id)
        .await
        .map_err(|_| internal_server_error())?
        .map(AxumJson)
        .ok_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to load imported preset".to_string(),
        ))
}

// (Installer Changelog endpoints removed; UI was removed in commit 42f74e3.)
// Original /api/installer-changelog handler code is gone. The orphan data file
// installer_changelog.json (if it exists on disk) is harmless; it's in .gitignore.

// ── Version Manager handlers ──────────────────────────────

async fn get_version() -> Result<AxumJson<crate::version::VersionInfo>, (StatusCode, String)> {
    use crate::version::{VersionInfo, VERSION, PKG_NAME, BUILD_TIME, GIT_COMMIT};
    use std::path::PathBuf;

    let exe = std::env::current_exe().unwrap_or_default();
    let data_dir = crate::storage::signage_data_dir();
    let static_dir = std::env::var("SIGNAGE_STATIC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| crate::version::static_dir_path());
    let backups_dir = data_dir.join("backups");
    let uploads_dir = crate::storage::media_uploads_dir();
    let install_dir = static_dir.parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("/home/board/server"));

    Ok(AxumJson(VersionInfo {
        version: VERSION.to_string(),
        release_tag: crate::version::release_tag().to_string(),
        pkg_name: PKG_NAME.to_string(),
        build_time: BUILD_TIME.to_string(),
        git_commit: GIT_COMMIT.to_string(),
        uptime_seconds: crate::version::uptime_seconds(),
        process_uptime_seconds: crate::version::process_uptime_seconds(),
        binary_path: exe.to_string_lossy().to_string(),
        install_dir: install_dir.to_string_lossy().to_string(),
        database_path: crate::postgres::describe_configured_database(),
        static_dir: static_dir.to_string_lossy().to_string(),
        backups_dir: backups_dir.to_string_lossy().to_string(),
        uploads_dir: uploads_dir.to_string_lossy().to_string(),
    }))
}

async fn list_audit_events_handler(
    State(state): State<RuntimeState>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<AxumJson<Vec<crate::models::AuditEvent>>, (StatusCode, String)> {
    let limit = params
        .get("limit")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(100)
        .clamp(1, 500);
    state
        .client_repository()
        .list_audit_events(limit)
        .await
        .map(AxumJson)
        .map_err(|_| internal_server_error())
}
#[derive(Deserialize)]
struct GithubUpdateSettingsPayload {
    auto_update: bool,
    #[serde(default = "default_github_release_channel")]
    release_channel: String,
}

fn default_github_release_channel() -> String {
    "stable".to_string()
}

async fn github_update_status_handler() -> AxumJson<crate::github_update::UpdateStatus> {
    AxumJson(crate::github_update::read_status())
}

async fn github_update_check_handler() -> Result<AxumJson<crate::github_update::UpdateStatus>, (StatusCode, String)> {
    crate::github_update::check_latest()
        .await
        .map(AxumJson)
        .map_err(|_| (StatusCode::BAD_GATEWAY, "GitHub update check failed".to_string()))
}

async fn github_update_settings_handler(
    AxumJson(payload): AxumJson<GithubUpdateSettingsPayload>,
) -> Result<AxumJson<crate::github_update::UpdateStatus>, (StatusCode, String)> {
    crate::github_update::save_settings(&crate::github_update::UpdateSettings {
        auto_update: payload.auto_update,
        release_channel: payload.release_channel,
    })
    .map_err(|_| internal_server_error())?;
    Ok(AxumJson(crate::github_update::read_status()))
}

async fn apply_github_update_handler(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
) -> Result<AxumJson<crate::version::UpdateResult>, (StatusCode, String)> {
    let result = match crate::github_update::apply_latest().await {
        Ok(Some(result)) => result,
        Ok(None) => {
            return Err((
                StatusCode::CONFLICT,
                "No newer stable GitHub release is available".to_string(),
            ));
        }
        Err(error) => {
            let _ = state
                .client_repository()
                .record_audit_event(
                    Some(&principal.username),
                    Some(&principal.role),
                    "server_update_import",
                    Some("github-latest"),
                    "failure",
                    Some("signed GitHub release rejected or failed"),
                    &Utc::now().to_rfc3339(),
                )
                .await;
            log::error!("GitHub update failed: {}", error);
            return Err((StatusCode::BAD_GATEWAY, "GitHub update failed".to_string()));
        }
    };
    let (configured_service, _) = crate::version::configured_service();
    let _ = state
        .client_repository()
        .record_audit_event(
            Some(&principal.username),
            Some(&principal.role),
            "server_update_import",
            Some("github-latest"),
            "success",
            Some("signed GitHub release applied; restarting service"),
            &Utc::now().to_rfc3339(),
        )
        .await;
    match tokio::task::spawn_blocking(crate::version::restart_configured_service).await {
        Ok(Ok(())) => Ok(AxumJson(result)),
        Ok(Err(error)) => {
            let message = format!("update applied but {configured_service} restart failed: {error}");
            let _ = crate::github_update::mark_error(&message);
            log::error!("{message}");
            Err(internal_server_error())
        }
        Err(error) => {
            let message = format!("update applied but restart task failed: {error}");
            let _ = crate::github_update::mark_error(&message);
            log::error!("{message}");
            Err(internal_server_error())
        }
    }
}

async fn rollback_github_update_handler(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
) -> Result<AxumJson<crate::version::RollbackResult>, (StatusCode, String)> {
    let result = tokio::task::spawn_blocking(crate::version::rollback_previous_update)
        .await
        .map_err(|_| internal_server_error())?
        .map_err(|_| (StatusCode::CONFLICT, "No previous application version is retained".to_string()))?;
    let _ = state
        .client_repository()
        .record_audit_event(
            Some(&principal.username),
            Some(&principal.role),
            "server_update_rollback",
            Some("github-release"),
            "success",
            Some("retained previous signed application version restored; restarting service"),
            &Utc::now().to_rfc3339(),
        )
        .await;
    match tokio::task::spawn_blocking(crate::version::restart_configured_service).await {
        Ok(Ok(())) => Ok(AxumJson(result)),
        Ok(Err(error)) => {
            let _ = crate::github_update::mark_error(format!("rollback applied but restart failed: {error}"));
            Err(internal_server_error())
        }
        Err(error) => {
            let _ = crate::github_update::mark_error(format!("rollback applied but restart task failed: {error}"));
            Err(internal_server_error())
        }
    }
}

const MAX_STATE_BUNDLE_BYTES: u64 = 1024 * 1024 * 1024;

fn attachment_headers(
    filename: &'static str,
    content_type: &'static str,
) -> [(axum::http::header::HeaderName, axum::http::HeaderValue); 2] {
    [
        (
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static(content_type),
        ),
        (
            axum::http::header::CONTENT_DISPOSITION,
            axum::http::HeaderValue::from_static(match filename {
                "ripley-player-client-bundle.tar.gz" => {
                    "attachment; filename=\"ripley-player-client-bundle.tar.gz\""
                }
                "ripley-player-client-bundle-install.sh" => {
                    "attachment; filename=\"ripley-player-client-bundle-install.sh\""
                }
                "screentra-cast-installers.tar.gz" => {
                    "attachment; filename=\"screentra-cast-installers.tar.gz\""
                }
                _ => "attachment",
            }),
        ),
    ]
}

async fn download_static_install_file(
    filename: &'static str,
    content_type: &'static str,
) -> Result<
    (
        [(axum::http::header::HeaderName, axum::http::HeaderValue); 2],
        Vec<u8>,
    ),
    (StatusCode, String),
> {
    let path = crate::version::static_dir_path()
        .join("install")
        .join(filename);
    let bundle_size = tokio::fs::metadata(&path)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "download file not available".to_string()))?
        .len();
    if bundle_size > MAX_STATE_BUNDLE_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "download file is too large".to_string(),
        ));
    }
    let bytes = read_bounded_async_file(&path, MAX_STATE_BUNDLE_BYTES)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "download file not available".to_string()))?;
    Ok((attachment_headers(filename, content_type), bytes))
}

async fn download_screentra_cast_installers_handler() -> Result<
    (
        [(axum::http::header::HeaderName, axum::http::HeaderValue); 2],
        Vec<u8>,
    ),
    (StatusCode, String),
> {
    download_static_install_file(
        "screentra-cast-installers.tar.gz",
        "application/gzip",
    )
    .await
}

// ── System Time / Timezone handlers ───────────────────────

#[derive(serde::Serialize)]
struct SystemTimeInfo {
    /// Local time in RFC3339 format (e.g. "2026-07-23T09:48:59-04:00")
    local_time: String,
    /// Local time formatted for display
    local_time_human: String,
    /// UTC time in RFC3339 format
    utc_time: String,
    /// Current IANA timezone (e.g. "America/New_York")
    timezone: String,
    /// Timezone abbreviation (e.g. "EDT")
    timezone_abbr: String,
    /// UTC offset in seconds
    utc_offset_seconds: i32,
    /// Whether NTP is active and synchronized
    ntp_active: bool,
    ntp_synchronized: bool,
    /// Whether the system clock is set
    rtc_time: String,
}

#[derive(serde::Deserialize)]
struct SetTimezoneBody {
    timezone: String,
}

#[derive(serde::Deserialize)]
struct SetClockBody {
    /// ISO 8601 timestamp, e.g. "2026-07-23T10:30:00" (treated as local time)
    local_datetime: String,
}

fn read_bounded_file(path: &StdPath, maximum_bytes: usize) -> Result<Vec<u8>, String> {
    let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("file is not regular".to_string());
    }
    if metadata.len() > maximum_bytes as u64 {
        return Err("file exceeds its bound".to_string());
    }
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take((maximum_bytes + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > maximum_bytes {
        return Err("file exceeds its bound".to_string());
    }
    Ok(bytes)
}

async fn read_bounded_async_file(path: &StdPath, maximum_bytes: u64) -> Result<Vec<u8>, String> {
    let metadata = tokio::fs::symlink_metadata(path)
        .await
        .map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("file is not regular".to_string());
    }
    if metadata.len() > maximum_bytes {
        return Err("file exceeds its bound".to_string());
    }
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(metadata.len().min(maximum_bytes) as usize);
    file.take(maximum_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > maximum_bytes {
        return Err("file exceeds its bound".to_string());
    }
    Ok(bytes)
}

fn bounded_command_output(
    mut command: Command,
    maximum: usize,
    timeout: Duration,
) -> Result<(std::process::ExitStatus, Vec<u8>), String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to spawn command: {}", e))?;
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("command stdout unavailable".to_string());
        }
    };
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take((maximum + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("failed to read command output: {}", e))?;
        Ok::<Vec<u8>, String>(bytes)
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err("command exceeded its timeout".to_string());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err(format!("failed to wait for command: {}", error));
            }
        }
    };
    let bytes = reader
        .join()
        .map_err(|_| "command output reader panicked".to_string())??;
    if bytes.len() > maximum {
        return Err("command output exceeds its bound".to_string());
    }
    Ok((status, bytes))
}

async fn terminate_bounded_child(
    child: &mut tokio::process::Child,
    write_task: &tokio::task::JoinHandle<Result<(), String>>,
    message: String,
) -> Result<std::process::Output, String> {
    let _ = child.kill().await;
    let _ = child.wait().await;
    write_task.abort();
    Err(message)
}

async fn bounded_async_status(
    mut command: tokio::process::Command,
    timeout: Duration,
) -> Result<std::process::ExitStatus, String> {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to spawn command: {error}"))?;
    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => Ok(status),
        Ok(Err(error)) => Err(format!("wait command: {error}")),
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err("command exceeded its timeout".to_string())
        }
    }
}

async fn bounded_async_command_output(
    mut command: tokio::process::Command,
    input: Vec<u8>,
    maximum: usize,
    timeout: Duration,
) -> Result<std::process::Output, String> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to spawn command: {error}"))?;
    let stdin = child.stdin.take();
    let write_task = tokio::spawn(async move {
        if let Some(mut stdin) = stdin {
            stdin
                .write_all(&input)
                .await
                .map_err(|error| error.to_string())?;
            stdin.shutdown().await.map_err(|error| error.to_string())?;
        }
        Ok::<(), String>(())
    });
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "command stdout unavailable".to_string())?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| "command stderr unavailable".to_string())?;
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let mut stdout_done = false;
    let mut stderr_done = false;
    let mut stdout_chunk = [0_u8; 8192];
    let mut stderr_chunk = [0_u8; 8192];
    let started = Instant::now();
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);

    while !stdout_done || !stderr_done {
        tokio::select! {
            result = stdout.read(&mut stdout_chunk), if !stdout_done => {
                match result {
                    Ok(0) => stdout_done = true,
                    Ok(count) => {
                        stdout_bytes.extend_from_slice(&stdout_chunk[..count]);
                        if stdout_bytes.len() > maximum {
                            return terminate_bounded_child(&mut child, &write_task, "command stdout exceeds its bound".to_string()).await;
                        }
                    }
                    Err(error) => return terminate_bounded_child(&mut child, &write_task, format!("read command stdout: {error}")).await,
                }
            }
            result = stderr.read(&mut stderr_chunk), if !stderr_done => {
                match result {
                    Ok(0) => stderr_done = true,
                    Ok(count) => {
                        stderr_bytes.extend_from_slice(&stderr_chunk[..count]);
                        if stderr_bytes.len() > maximum {
                            return terminate_bounded_child(&mut child, &write_task, "command stderr exceeds its bound".to_string()).await;
                        }
                    }
                    Err(error) => return terminate_bounded_child(&mut child, &write_task, format!("read command stderr: {error}")).await,
                }
            }
            _ = &mut deadline => {
                return terminate_bounded_child(&mut child, &write_task, "command exceeded its timeout".to_string()).await;
            }
        }
    }

    let remaining = timeout.saturating_sub(started.elapsed());
    let status = match tokio::time::timeout(remaining, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(error)) => return terminate_bounded_child(&mut child, &write_task, format!("wait for command: {error}")).await,
        Err(_) => return terminate_bounded_child(&mut child, &write_task, "command exceeded its timeout".to_string()).await,
    };
    let _ = write_task.await;
    Ok(std::process::Output {
        status,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
    })
}

fn run_sudo(args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("sudo");
    command.arg("-n").args(args);
    let (status, bytes) = bounded_command_output(command, 64 * 1024, Duration::from_secs(30))?;
    if !status.success() {
        return Err(format!(
            "sudo {} failed (exit {:?})",
            args.join(" "),
            status.code(),
        ));
    }
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

async fn get_system_time() -> Result<AxumJson<SystemTimeInfo>, (StatusCode, String)> {
    // Use timedatectl to get authoritative status
    let mut timedatectl = Command::new("timedatectl");
    timedatectl.arg("show");
    let (status, stdout_bytes) = bounded_command_output(
        timedatectl,
        64 * 1024,
        Duration::from_secs(30),
    ).map_err(|_| internal_server_error())?;
    if !status.success() {
        return Err(internal_server_error());
    }
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let mut timezone = String::new();
    let mut ntpsynchronized = false;
    let mut ntp = false;
    for line in stdout.lines() {
        if let Some(v) = line.strip_prefix("Timezone=") {
            timezone = v.to_string();
        } else if let Some(v) = line.strip_prefix("NTPSynchronized=") {
            ntpsynchronized = v == "yes";
        } else if let Some(v) = line.strip_prefix("NTP=") {
            ntp = v == "yes";
        }
    }

    // Use chrono::Local for the local time, formatted with offset
    let now_local = chrono::Local::now();
    let now_utc = chrono::Utc::now();
    let offset = now_local.offset();
    let offset_seconds = offset.local_minus_utc();
    let offset_hours = offset_seconds / 3600;
    let offset_minutes = (offset_seconds.abs() % 3600) / 60;
    let offset_str = format!(
        "{}{:02}:{:02}",
        if offset_seconds >= 0 { "+" } else { "-" },
        offset_hours.abs(),
        offset_minutes
    );

    // Format local time with offset for RFC3339
    let local_rfc3339 = format!("{}{}", now_local.format("%Y-%m-%dT%H:%M:%S"), offset_str);

    // Get timezone abbreviation by parsing the date output
    let mut date_command = Command::new("date");
    date_command.arg("+%Z").env("TZ", &timezone);
    let abbr_output = bounded_command_output(date_command, 4096, Duration::from_secs(30))
        .ok()
        .filter(|(status, _)| status.success())
        .map(|(_, bytes)| String::from_utf8_lossy(&bytes).trim().to_string())
        .unwrap_or_else(|| timezone.split('/').next_back().unwrap_or("").to_string());

    Ok(AxumJson(SystemTimeInfo {
        local_time: local_rfc3339,
        local_time_human: now_local.format("%Y-%m-%d %I:%M:%S %p").to_string(),
        utc_time: now_utc.to_rfc3339(),
        timezone,
        timezone_abbr: abbr_output,
        utc_offset_seconds: offset_seconds,
        ntp_active: ntp,
        ntp_synchronized: ntpsynchronized,
        rtc_time: String::new(), // Could query, but not critical
    }))
}

fn validate_timezone_identifier(timezone: &str) -> Result<(), (StatusCode, String)> {
    let path = std::path::Path::new(timezone);
    if timezone.is_empty()
        || timezone.len() > 128
        || timezone.chars().any(|character| character.is_control())
        || path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_)
            )
        })
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid timezone".to_string()));
    }
    Ok(())
}

async fn set_timezone(
    AxumJson(body): AxumJson<SetTimezoneBody>,
) -> Result<StatusCode, (StatusCode, String)> {
    let tz = body.timezone.trim();
    validate_timezone_identifier(tz)?;
    // Verify the timezone exists in the zoneinfo database
    let zoneinfo_path = format!("/usr/share/zoneinfo/{}", tz);
    if !std::path::Path::new(&zoneinfo_path).exists() {
        return Err((StatusCode::BAD_REQUEST, format!("Unknown timezone: {}", tz)));
    }
    log::info!("Setting timezone to {}", tz);
    run_sudo(&["timedatectl", "set-timezone", tz])
        .map_err(|_| internal_server_error())?;
    Ok(StatusCode::NO_CONTENT)
}

fn validate_local_datetime(value: &str) -> Result<(), (StatusCode, String)> {
    if value.len() > 32
        || value.chars().any(|character| character.is_control())
        || chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S").is_err()
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid local datetime".to_string()));
    }
    Ok(())
}

async fn set_clock(
    AxumJson(body): AxumJson<SetClockBody>,
) -> Result<StatusCode, (StatusCode, String)> {
    // The body.local_datetime is interpreted in the CURRENT system timezone.
    // We use timedatectl set-time which takes "YYYY-MM-DD HH:MM:SS" and interprets
    // it in the system timezone. Because NTP may be enabled (which prevents manual
    // time changes), we temporarily disable NTP, set the time, then re-enable NTP.
    let s = body.local_datetime.trim();
    validate_local_datetime(s)?;
    log::info!("Setting system clock to {}", s);
    // Disable NTP
    let _ = run_sudo(&["timedatectl", "set-ntp", "false"]);
    // Set the time
    let res = run_sudo(&["timedatectl", "set-time", s]);
    // Always try to re-enable NTP, regardless of whether the time-set succeeded
    let _ = run_sudo(&["timedatectl", "set-ntp", "true"]);
    res.map_err(|_| internal_server_error())?;
    Ok(StatusCode::NO_CONTENT)
}

async fn sync_ntp() -> Result<StatusCode, (StatusCode, String)> {
    log::info!("Triggering NTP sync");
    // Just restart systemd-timesyncd to force a re-sync from network
    // Try chrony first (most common on modern Ubuntu), fall back to systemd-timesyncd.
    let chrony_res = run_sudo(&["chronyc", "tracking"]);
    if chrony_res.is_ok() {
        run_sudo(&["chronyc", "makestep"]).map_err(|_| internal_server_error())?;
    } else {
        run_sudo(&["systemctl", "restart", "systemd-timesyncd"])
            .map_err(|_| internal_server_error())?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/system/maintenance/purge-sessions
///
/// Delete all `sessions` rows whose `expires_at` is in the past.
/// Sessions are written on every login, so this table grows without
/// bound if never cleaned. Idempotent. The caller may want to VACUUM
/// afterwards to reclaim disk space.
async fn purge_sessions(
    State(state): State<crate::auth::AuthAppState>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    let rows = state
        .repository
        .purge_expired_sessions()
        .await
        .map_err(|_| internal_server_error())?;
    log::info!("purged {rows} expired sessions");
    Ok(AxumJson(serde_json::json!({"deleted": rows})))
}

#[derive(Debug, Deserialize)]
struct MaintenanceReadOnlyRequest {
    enabled: bool,
    #[serde(default)]
    reason: Option<String>,
}

/// GET /api/system/maintenance
async fn get_maintenance_status() -> AxumJson<crate::maintenance::MaintenanceStatus> {
    AxumJson(crate::maintenance::status())
}

/// POST /api/system/maintenance/read-only
async fn set_maintenance_read_only(
    State(state): State<RuntimeState>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    Json(payload): Json<MaintenanceReadOnlyRequest>,
) -> Result<AxumJson<crate::maintenance::MaintenanceStatus>, (StatusCode, String)> {
    let store = crate::state_store::StateStore::new(state.postgres_store());
    let actor = principal
        .as_ref()
        .map(|Extension(principal)| principal.username.as_str());
    let role = principal
        .as_ref()
        .map(|Extension(principal)| principal.role.as_str());
    let status = crate::maintenance::set_read_only(
        &store,
        payload.enabled,
        payload.reason.as_deref(),
        actor,
    )
    .await
    .map_err(|error| {
        log::error!("failed to persist read-only maintenance state: {error}");
        internal_server_error()
    })?;
    let detail = serde_json::json!({
        "enabled": status.enabled,
        "reason": status.reason,
        "since": status.since,
    });
    let _ = state
        .client_repository()
        .record_audit_event(
            actor,
            role,
            "maintenance_read_only",
            Some("server"),
            "success",
            Some(&detail.to_string()),
            &Utc::now().to_rfc3339(),
        )
        .await;
    log::info!(
        "read-only maintenance {} by {}",
        if status.enabled { "enabled" } else { "disabled" },
        actor.unwrap_or("unknown")
    );
    Ok(AxumJson(status))
}

/// GET /api/system/health
///
/// Lightweight health probe for monitoring (Uptime Kuma, Prometheus
/// blackbox, etc.). Returns:
///   * `db_ok` - true (always, if the request returned at all)
///   * `stale_clients` - count of clients whose last_seen is more
///     than 5 minutes ago (and not virtual)
///   * `server_time` - RFC3339 timestamp
///   * `version` - server binary version string
/// Does NOT require auth (so a load balancer can probe it), but the
/// endpoint is cheap and leaks only counts / time.
async fn get_system_health(
    State(repository): State<ClientRepository>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    let stale = repository
        .count_stale_clients(crate::checkin::stale_threshold_secs())
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(serde_json::json!({
        "db_ok": true,
        "stale_clients": stale,
        "server_time": chrono::Utc::now().to_rfc3339(),
        "version": crate::version::VERSION,
    })))
}

/// Process liveness probe. This intentionally does not touch the database.
async fn get_system_liveness() -> AxumJson<serde_json::Value> {
    AxumJson(serde_json::json!({
        "status": "alive",
        "server_time": chrono::Utc::now().to_rfc3339(),
        "version": crate::version::VERSION,
    }))
}

/// Readiness probe. A database query is required before reporting ready.
async fn get_system_readiness(
    State(state): State<RuntimeState>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, AxumJson<serde_json::Value>)> {
    match state
        .client_repository
        .count_stale_clients(crate::checkin::stale_threshold_secs())
        .await
    {
        Ok(_) => {
            state.metrics.record_readiness(true);
            Ok(AxumJson(serde_json::json!({
                "status": "ready",
                "db_ok": true,
                "read_only": crate::maintenance::is_read_only(),
                "server_time": chrono::Utc::now().to_rfc3339(),
                "version": crate::version::VERSION,
            })))
        }
        Err(_) => {
            state.metrics.record_readiness(false);
            Err((
                StatusCode::SERVICE_UNAVAILABLE,
                AxumJson(serde_json::json!({
                    "status": "not_ready",
                    "db_ok": false,
                    "read_only": crate::maintenance::is_read_only(),
                    "server_time": chrono::Utc::now().to_rfc3339(),
                })),
            ))
        }
    }
}

async fn get_metrics(State(state): State<RuntimeState>) -> axum::response::Response {
    axum::response::Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", "text/plain; version=0.0.4; charset=utf-8")
        .body(axum::body::Body::from(state.metrics.render_prometheus()))
        .expect("metrics response builder")
}

/// GET /api/schedule-runs?limit=N
///
/// Return the most recent `schedule_runs` audit log rows, newest
/// first. Default limit 50, capped at 500. Each row records one
/// schedule fire: which schedule, what action, what target, whether
/// the dispatch succeeded, and a free-form message (e.g. the
/// reason a power_on schedule was skipped).
async fn list_schedule_runs(
    State(repository): State<ClientRepository>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Result<AxumJson<Vec<crate::models::ScheduleRun>>, (StatusCode, String)> {
    let limit: i64 = params
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(50);
    let rows = repository
        .list_schedule_runs(limit)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(rows))
}

// ── Reset default widget presets ────────────────────────────
// Reads the bundled default-templates.json, deletes any existing presets whose
// ID starts with "default-", and re-creates the defaults fresh.
async fn reset_default_widget_presets(
    State(repository): State<ClientRepository>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    // Read the default templates from the static file
    let path = std::path::Path::new("static/default-templates.json");
    let raw = String::from_utf8(read_bounded_file(path, 1024 * 1024).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Unable to read default templates".to_string(),
        )
    })?)
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Unable to read default templates".to_string(),
        )
    })?;
    let arr: Vec<serde_json::Value> = serde_json::from_str(&raw).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Unable to parse default templates".to_string(),
        )
    })?;

    // Delete existing defaults (everything with id starting with "default-")
    let existing = repository
        .list_widget_presets(None)
        .await
        .map_err(|_| internal_server_error())?;
    let mut deleted = 0;
    for p in existing {
        if p.id.starts_with("default-") {
            repository
                .delete_widget_preset(&p.id)
                .await
                .map_err(|_| internal_server_error())?;
            deleted += 1;
        }
    }

    // Re-create from the file
    let now = chrono::Utc::now().to_rfc3339();
    let mut created = 0;
    for item in &arr {
        let id = item
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("Default")
            .to_string();
        let widget_type = item
            .get("widget_type")
            .and_then(|v| v.as_str())
            .unwrap_or("text")
            .to_string();
        let props = item.get("props").cloned().unwrap_or(serde_json::json!({}));
        let assets = item.get("assets").cloned().unwrap_or(serde_json::json!([]));
        if id.is_empty() {
            continue;
        }
        let props_json = serde_json::to_string(&props).unwrap_or_else(|_| "{}".to_string());
        repository
            .create_widget_preset(&id, &name, &widget_type, &props_json, &now)
            .await
            .map_err(|_| internal_server_error())?;
        if let Some(a) = assets.as_array() {
            for asset in a {
                let kind = asset
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("weather_icon")
                    .to_string();
                let key = asset
                    .get("key")
                    .and_then(|v| v.as_str())
                    .unwrap_or("0")
                    .to_string();
                let url = asset
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                validate_widget_preset_asset(&kind, &key, &url)?;
                let asset_id = uuid::Uuid::new_v4().to_string();
                repository
                    .upsert_widget_preset_asset(&WidgetPresetAsset {
                        id: asset_id,
                        preset_id: id.clone(),
                        kind,
                        key,
                        url,
                    })
                    .await
                    .map_err(|_| internal_server_error())?;
            }
        }
        created += 1;
    }

    Ok(AxumJson(serde_json::json!({
        "deleted": deleted,
        "created": created,
        "message": format!("Reset {} default template(s) and created {} fresh", deleted, created),
    })))
}

#[derive(Debug, Deserialize)]
struct InitialAdminRequest {
    username: String,
    #[serde(default)]
    display_name: Option<String>,
    password: String,
    #[serde(default)]
    show_emergency_page: Option<bool>,
}

async fn setup_status(
    State(state): State<crate::auth::AuthAppState>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    let active_admins = state
        .repository
        .count_active_admins()
        .await
        .map_err(|_| internal_server_error())?;
    let repository = ClientRepository::Postgres(state.repository.postgres_store());
    let show_emergency_page = crate::emergency_page::is_enabled(&repository)
        .await
        .unwrap_or(false);
    Ok(AxumJson(serde_json::json!({
        "setup_required": active_admins == 0,
        "show_emergency_page": show_emergency_page,
    })))
}

async fn create_initial_admin(
    State(state): State<crate::auth::AuthAppState>,
    Json(payload): Json<InitialAdminRequest>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    let username = normalize_username(&payload.username)?;
    if username == "admin" {
        return Err((
            StatusCode::BAD_REQUEST,
            "Choose a username other than the built-in admin name".to_string(),
        ));
    }
    if payload.password.len() < 12 {
        return Err((
            StatusCode::BAD_REQUEST,
            "Initial admin password must be at least 12 characters".to_string(),
        ));
    }
    let display_name = payload
        .display_name
        .unwrap_or_else(|| username.clone())
        .trim()
        .to_string();
    let now = Utc::now().to_rfc3339();
    let id = Uuid::new_v4().to_string();
    let hash = crate::auth::hash_password(&payload.password);
    let created = state
        .repository
        .create_initial_admin(&id, &username, &display_name, &hash, &now)
        .await
        .map_err(|e| {
            if e.to_ascii_lowercase().contains("unique") {
                (StatusCode::CONFLICT, "Username already exists".to_string())
            } else {
                internal_server_error()
            }
        })?;
    if !created {
        return Err((
            StatusCode::CONFLICT,
            "Initial setup is already complete".to_string(),
        ));
    }
    let token = state.auth.issue_for(&username, "admin");
    let expires_at = Utc::now().timestamp() + state.auth.ttl_seconds() as i64;
    state
        .repository
        .create_session(&token, &username, expires_at)
        .await
        .map_err(|_| internal_server_error())?;
    let repository = ClientRepository::Postgres(state.repository.postgres_store());
    let show_emergency_page = crate::emergency_page::apply_setup_choice(
        &repository,
        payload.show_emergency_page,
    )
    .await
    .map_err(|_| internal_server_error())?;
    Ok(AxumJson(serde_json::json!({
        "token": token,
        "expires_in": state.auth.ttl_seconds(),
        "username": username,
        "role": "admin",
        "setup_required": false,
        "show_emergency_page": show_emergency_page,
    })))
}

#[derive(Debug, Serialize)]
struct UserInfo {
    id: String,
    username: String,
    display_name: String,
    role: String,
    active: bool,
    created_at: String,
    updated_at: String,
    last_login_at: Option<String>,
    #[serde(default)]
    scopes: Vec<crate::scope::UserScope>,
}

#[derive(Debug, Deserialize)]
struct CreateUserRequest {
    username: String,
    #[serde(default)]
    display_name: Option<String>,
    role: String,
    password: String,
    #[serde(default = "default_true")]
    active: bool,
    #[serde(default)]
    scopes: Vec<crate::scope::UserScope>,
}

#[derive(Debug, Deserialize)]
struct UpdateUserRequest {
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    active: Option<bool>,
    #[serde(default)]
    scopes: Option<Vec<crate::scope::UserScope>>,
}

fn default_true() -> bool {
    true
}

const MAX_USER_DISPLAY_NAME_BYTES: usize = 256;
const MAX_USER_PASSWORD_BYTES: usize = 1024;

fn validate_password(password: &str) -> Result<(), (StatusCode, String)> {
    if password.len() < 8 || password.len() > MAX_USER_PASSWORD_BYTES {
        return Err((
            StatusCode::BAD_REQUEST,
            "Password must be 8-1024 bytes".to_string(),
        ));
    }
    Ok(())
}

fn normalize_display_name(display_name: &str) -> Result<String, (StatusCode, String)> {
    let value = display_name.trim().to_string();
    if value.len() > MAX_USER_DISPLAY_NAME_BYTES {
        return Err((
            StatusCode::BAD_REQUEST,
            "Display name is too long".to_string(),
        ));
    }
    Ok(value)
}

fn validate_user_id(id: &str) -> Result<(), (StatusCode, String)> {
    if id.trim().is_empty() || id.len() > 128 {
        return Err((StatusCode::BAD_REQUEST, "Invalid user identifier".to_string()));
    }
    Ok(())
}

fn normalize_username(username: &str) -> Result<String, (StatusCode, String)> {
    let u = username.trim().to_lowercase();
    if u.len() < 2 || u.len() > 48 {
        return Err((
            StatusCode::BAD_REQUEST,
            "Username must be 2-48 characters".to_string(),
        ));
    }
    if !u
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Username may only contain letters, numbers, dot, dash, and underscore".to_string(),
        ));
    }
    Ok(u)
}

fn normalize_role(role: &str) -> Result<String, (StatusCode, String)> {
    let r = role.trim().to_lowercase();
    match r.as_str() {
        "admin" | "layout-manager" | "operator" | "viewer" | "contributor" => Ok(r),
        _ => Err((
            StatusCode::BAD_REQUEST,
            "Role must be admin, layout-manager, operator, viewer, or contributor".to_string(),
        )),
    }
}

fn user_from_record(record: crate::records::UserRecord) -> UserInfo {
    UserInfo {
        id: record.id,
        username: record.username,
        display_name: record.display_name,
        role: record.role,
        active: record.active,
        created_at: record.created_at,
        updated_at: record.updated_at,
        last_login_at: record.last_login_at,
        scopes: Vec::new(),
    }
}

async fn user_from_record_with_scopes(
    repository: &crate::auth::AuthRepository,
    record: crate::records::UserRecord,
) -> Result<UserInfo, (StatusCode, String)> {
    let mut info = user_from_record(record);
    info.scopes = repository
        .list_user_scopes(&info.username)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(info)
}

async fn get_me(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    let filter = crate::scope::load_filter(&repository, &principal)
        .await
        .map_err(|_| internal_server_error())?;
    let show_emergency_page = crate::emergency_page::is_enabled(&repository)
        .await
        .unwrap_or(false);
    // Fail open so a pending request is never hidden by a transient read error.
    let approvals_enabled = crate::layout_approvals::approvals_enabled(&repository)
        .await
        .unwrap_or(true);
    let approvals_visible = crate::layout_approvals::approvals_visible(&repository, &principal)
        .await
        .unwrap_or(true);
    Ok(AxumJson(serde_json::json!({
        "username": principal.username,
        "role": principal.role,
        "scopes": filter.scopes,
        "capabilities": filter.capabilities(),
        "unrestricted": filter.is_unrestricted(),
        "show_emergency_page": show_emergency_page,
        "approvals_enabled": approvals_enabled,
        "approvals_visible": approvals_visible,
    })))
}

async fn get_scope_catalog(
    State(repository): State<ClientRepository>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    let (sites, buildings, clients, folders) = repository
        .postgres_store()
        .list_scope_catalog()
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(serde_json::json!({
        "sites": sites,
        "buildings": buildings,
        "clients": clients,
        "folders": folders.into_iter().map(|(id, name)| serde_json::json!({"id": id, "name": name})).collect::<Vec<_>>(),
    })))
}

async fn require_admin_user_manager(
    auth: &crate::auth::AuthState,
    headers: &HeaderMap,
) -> Result<(), (StatusCode, String)> {
    let payload = match crate::auth::extract_token(headers).as_deref() {
        Some(token) => auth.token_payload(token).await,
        None => None,
    };
    let role = payload
        .as_ref()
        .and_then(|p| p.get("role"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if role == "admin" {
        Ok(())
    } else {
        Err((StatusCode::FORBIDDEN, "Admin role required".to_string()))
    }
}

async fn list_users(
    State(state): State<crate::auth::AuthAppState>,
    headers: HeaderMap,
) -> Result<AxumJson<Vec<UserInfo>>, (StatusCode, String)> {
    require_admin_user_manager(&state.auth, &headers).await?;
    let users = state
        .repository
        .list_users()
        .await
        .map_err(|_| internal_server_error())?;
    let all_scopes = state
        .repository
        .list_all_user_scopes()
        .await
        .map_err(|_| internal_server_error())?;
    let mut by_user: HashMap<String, Vec<crate::scope::UserScope>> = HashMap::new();
    for (username, scope) in all_scopes {
        by_user.entry(username).or_default().push(scope);
    }
    Ok(AxumJson(
        users
            .into_iter()
            .map(|record| {
                let mut info = user_from_record(record);
                info.scopes = by_user.remove(&info.username).unwrap_or_default();
                info
            })
            .collect(),
    ))
}

async fn get_user(
    State(state): State<crate::auth::AuthAppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<AxumJson<UserInfo>, (StatusCode, String)> {
    require_admin_user_manager(&state.auth, &headers).await?;
    validate_user_id(&id)?;
    let user = state
        .repository
        .get_user(&id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "User not found".to_string()))?;
    Ok(AxumJson(user_from_record_with_scopes(&state.repository, user).await?))
}

async fn create_user(
    State(state): State<crate::auth::AuthAppState>,
    headers: HeaderMap,
    Json(payload): Json<CreateUserRequest>,
) -> Result<AxumJson<UserInfo>, (StatusCode, String)> {
    require_admin_user_manager(&state.auth, &headers).await?;
    let username = normalize_username(&payload.username)?;
    let role = normalize_role(&payload.role)?;
    validate_password(&payload.password)?;
    let display_name = normalize_display_name(
        &payload
            .display_name
            .unwrap_or_else(|| username.clone()),
    )?;
    let now = Utc::now().to_rfc3339();
    let id = Uuid::new_v4().to_string();
    let hash = crate::auth::hash_password(&payload.password);
    state
        .repository
        .create_user(
            &id,
            &username,
            &display_name,
            &role,
            &hash,
            payload.active,
            &now,
        )
        .await
        .map_err(|e| {
            if e.contains("UNIQUE") {
                (StatusCode::CONFLICT, "Username already exists".to_string())
            } else {
                internal_server_error()
            }
        })?;
    let scopes = crate::scope::normalize_scopes(&payload.scopes)
        .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    if !scopes.is_empty() {
        state
            .repository
            .replace_user_scopes(&username, &scopes)
            .await
            .map_err(|_| internal_server_error())?;
        audit_scope_change(&state, &headers, &username, &scopes).await;
    }
    let user = state
        .repository
        .get_user(&id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::INTERNAL_SERVER_ERROR, "User insert failed".to_string()))?;
    Ok(AxumJson(user_from_record_with_scopes(&state.repository, user).await?))
}

async fn update_user(
    State(state): State<crate::auth::AuthAppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(payload): Json<UpdateUserRequest>,
) -> Result<AxumJson<UserInfo>, (StatusCode, String)> {
    require_admin_user_manager(&state.auth, &headers).await?;
    validate_user_id(&id)?;
    let current = state
        .repository
        .get_user(&id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "User not found".to_string()))?;
    let username = match payload.username {
        Some(v) => normalize_username(&v)?,
        None => current.username.clone(),
    };
    let display_name = normalize_display_name(
        &payload
            .display_name
            .unwrap_or_else(|| current.display_name.clone()),
    )?;
    let role = match payload.role {
        Some(v) => normalize_role(&v)?,
        None => current.role.clone(),
    };
    let active = payload.active.unwrap_or(current.active);
    if current.role == "admin"
        && current.active
        && (role != "admin" || !active)
        && state
            .repository
            .count_active_admins()
            .await
            .unwrap_or(0)
            <= 1
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Cannot demote or disable the last active admin user".to_string(),
        ));
    }
    let now = Utc::now().to_rfc3339();
    let password_hash = if let Some(password) = payload.password {
        validate_password(&password)?;
        Some(crate::auth::hash_password(&password))
    } else {
        None
    };
    let updated = state
        .repository
        .update_user(
            &id,
            &username,
            &display_name,
            &role,
            password_hash.as_deref(),
            active,
            &now,
        )
        .await
        .map_err(|e| {
            if e.contains("UNIQUE") {
                (StatusCode::CONFLICT, "Username already exists".to_string())
            } else {
                internal_server_error()
            }
        })?;
    if !updated {
        return Err((StatusCode::NOT_FOUND, "User not found".to_string()));
    }
    if let Some(raw_scopes) = payload.scopes {
        let scopes = crate::scope::normalize_scopes(&raw_scopes)
            .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
        let previous = state
            .repository
            .list_user_scopes(&username)
            .await
            .map_err(|_| internal_server_error())?;
        state
            .repository
            .replace_user_scopes(&username, &scopes)
            .await
            .map_err(|_| internal_server_error())?;
        if previous != scopes {
            audit_scope_change(&state, &headers, &username, &scopes).await;
        }
    }
    let user = state
        .repository
        .get_user(&id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::INTERNAL_SERVER_ERROR, "User update failed".to_string()))?;
    Ok(AxumJson(user_from_record_with_scopes(&state.repository, user).await?))
}

async fn audit_scope_change(
    state: &crate::auth::AuthAppState,
    headers: &HeaderMap,
    username: &str,
    scopes: &[crate::scope::UserScope],
) {
    let payload = match crate::auth::extract_token(headers).as_deref() {
        Some(token) => state.auth.token_payload(token).await,
        None => None,
    };
    let actor = payload
        .as_ref()
        .and_then(|value| value.get("sub"))
        .and_then(|value| value.as_str())
        .unwrap_or("admin");
    let role = payload
        .as_ref()
        .and_then(|value| value.get("role"))
        .and_then(|value| value.as_str())
        .unwrap_or("admin");
    let detail = serde_json::json!({ "scopes": scopes }).to_string();
    let _ = state
        .repository
        .record_audit_event(
            actor,
            role,
            "user.scopes",
            username,
            "ok",
            &detail,
            &Utc::now().to_rfc3339(),
        )
        .await;
}

async fn delete_user(
    State(state): State<crate::auth::AuthAppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_admin_user_manager(&state.auth, &headers).await?;
    validate_user_id(&id)?;
    let current = state
        .repository
        .get_user(&id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "User not found".to_string()))?;
    if current.role == "admin"
        && current.active
        && state
            .repository
            .count_active_admins()
            .await
            .unwrap_or(0)
            <= 1
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Cannot delete the last active admin user".to_string(),
        ));
    }
    let deleted = state
        .repository
        .delete_user_record(&id)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(
        serde_json::json!({"deleted": deleted, "username": current.username}),
    ))
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ConnectedClientInfo {
    pub(crate) id: String,
    pairing_code: String,
    name: String,
    address: String,
    role: String,
    pub(crate) status: String,
    enrolled: bool,
    version: Option<String>,
    uptime_seconds: Option<u64>,
    pub(crate) cpu_usage: Option<f32>,
    memory_used: Option<u64>,
    memory_total: Option<u64>,
    disk_used: Option<u64>,
    disk_total: Option<u64>,
    active_layout_id: Option<String>,
    assigned_layout_id: Option<String>,
    pub(crate) last_seen: String,
    last_command_result: Option<serde_json::Value>,
    last_command_at: Option<String>,
    max_displays: Option<i64>,
    installer_detected_max_displays: Option<i64>,
    touch_binding: Option<serde_json::Value>,
    theme: Option<String>,
    is_virtual: bool,
    next_checkin_seconds: u64,
    #[serde(default)]
    site: Option<String>,
    #[serde(default)]
    building: Option<String>,
    #[serde(default)]
    pub(crate) update_ring: Option<String>,
    #[serde(default)]
    pub(crate) last_update_result: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) prefetch: Option<serde_json::Value>,
}

async fn refresh_checkin_policy(repository: &ClientRepository) -> crate::checkin::CheckinPolicy {
    let store = crate::state_store::StateStore::new(repository.postgres_store());
    crate::checkin::refresh_from_store(&store).await
}

fn advertised_checkin_seconds() -> u64 {
    crate::checkin::effective_interval_seconds_cached()
}

/// Short physical-confirmation code shared by the server card and the client
/// display. It is a correlation value, not a credential.
fn client_pairing_code(client_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"screentra-cast-pairing-v1\0");
    hasher.update(client_id.as_bytes());
    let digest = hasher.finalize();
    let value = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{value:06}")
}

#[derive(Debug, Deserialize)]
struct CreateVirtualClientRequest {
    name: Option<String>,
}

#[derive(Debug, Serialize)]
struct VirtualClientResponse {
    id: String,
    name: String,
    url: String,
}
#[derive(Debug, Deserialize)]struct SetVirtualClientLayoutRequest {    layout_id: Option<String>,}

#[derive(Debug, Deserialize)]
pub(crate) struct ClientRegisterRequest {
    client_id: Option<String>,
    hostname: Option<String>,
    address: Option<String>,
    role: Option<String>,
    version: Option<String>,
    uptime_seconds: Option<u64>,
    cpu_usage: Option<f32>,
    #[serde(default)]
    cpu_temp: Option<f32>,
    memory_used: Option<u64>,
    memory_total: Option<u64>,
    disk_used: Option<u64>,
    disk_total: Option<u64>,
    active_layout_id: Option<String>,
    #[serde(default)]
    active_layout_revision: Option<i64>,
    #[serde(default)]
    last_command_result: Option<serde_json::Value>,
    #[serde(default)]
    last_command_at: Option<String>,
    #[serde(default)]
    displays: Vec<DisplayReport>,
    /// True when this payload came from the installed Ripley player client.
    /// This keeps the client protocol explicit and distinguishes real players
    /// from generic LAN devices found by network discovery.
    #[serde(default)]
    client_agent: bool,
    /// Human-readable identity source, e.g. "persistent_client_id". The server
    /// keys persistence on client_id, so address changes update the same row.
    #[serde(default)]
    identity_source: Option<String>,
    /// Number of displays the player's installer detected at install time
    /// (count of DRM connectors with `status=connected`).
    /// Stored verbatim as `clients.installer_detected_max_displays`.
    #[serde(default)]
    installer_detected_max_displays: Option<i64>,
    /// Operator-set cap (NULL means no override, follow installer_detected).
    /// Stored verbatim as `clients.max_displays`.
    #[serde(default)]
    max_displays: Option<i64>,
    #[serde(default)]
    touch_binding: Option<serde_json::Value>,
    #[serde(default)]
    theme: Option<String>,
    /// Raw player credential supplied only over the verified TLS connection;
    /// the server hashes it immediately and never persists or logs it.
    #[serde(default)]
    client_auth_token: Option<String>,
    /// Optional list of servers this client could not reach. Older clients omit
    /// the field; empty or missing values are ignored.
    #[serde(default)]
    pub(crate) failed_servers: Vec<String>,
    /// Optional site hint from the player. Applied only when `clients.site`
    /// is still NULL, so an admin-assigned tag is never overwritten.
    #[serde(default)]
    site: Option<String>,
    /// Optional per-display watchdog report from current clients. Older clients
    /// omit the field. Malformed entries are ignored rather than rejecting the
    /// heartbeat.
    #[serde(default)]
    watchdog: Option<serde_json::Value>,
    /// Optional latest player update/rollback result. Older clients omit it.
    #[serde(default)]
    last_update_result: Option<serde_json::Value>,
    /// Optional media-prefetch staging report. Older clients omit it.
    #[serde(default)]
    prefetch: Option<serde_json::Value>,
    /// True when this player can show emergency overlays. Older clients omit it.
    #[serde(default)]
    pub(crate) emergency: Option<bool>,
    /// True when the player reports a localhost CUPS instance. Older clients omit it.
    #[serde(default)]
    pub(crate) cups_ready: Option<bool>,
}

#[derive(Debug, Deserialize, Clone)]
struct DisplayReport {
    display_index: i64,
    #[serde(default)]
    connector: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    refresh_rate: Option<f32>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    active_layout_id: Option<String>,
    #[serde(default)]
    active_layout_revision: Option<i64>,
    #[serde(default)]
    last_error: Option<String>,
    #[serde(default)]
    display_key: Option<String>,
    #[serde(default)]
    gpu: Option<String>,
    #[serde(default)]
    gpu_driver: Option<String>,
    #[serde(default)]
    drm_device: Option<String>,
}

async fn adopt_client(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    let changed = repository
        .set_client_enrolled(&id)
        .await
        .map_err(|_| internal_server_error())?;
    if !changed {
        let exists = repository
            .get_client_virtual_flag(&id)
            .await
            .map_err(|_| internal_server_error())?;
        return Err(match exists {
            Some(true) => (
                StatusCode::BAD_REQUEST,
                "Virtual clients do not require adoption".to_string(),
            ),
            Some(false) => (StatusCode::CONFLICT, "Client is already adopted".to_string()),
            None => (StatusCode::NOT_FOUND, "Client not found".to_string()),
        });
    }
    Ok(AxumJson(serde_json::json!({"id": id, "enrolled": true})))
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ClientListQuery {
    #[serde(default)]
    site: Option<String>,
    #[serde(default)]
    building: Option<String>,
}

pub(crate) async fn connected_clients(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    Query(query): Query<ClientListQuery>,
) -> Result<AxumJson<Vec<ConnectedClientInfo>>, (StatusCode, String)> {
    let _ = refresh_checkin_policy(&repository).await;
    let rows = repository.list_registered_clients().await.unwrap_or_default();
    let mut clients = collect_connected_clients_from_rows(rows, false);
    crate::client_updates::attach_update_rings(&repository, &mut clients).await;
    crate::client_updates::attach_last_update_results(&repository, &mut clients).await;
    crate::prefetch::attach_prefetch_status(&repository, &mut clients).await;
    let filter = crate::scope::filter_from_principal(
        &repository,
        principal.as_ref().map(|Extension(p)| p),
    )
    .await?;
    clients.retain(|client| {
        filter.allows_client(&client.id, client.site.as_deref(), client.building.as_deref())
    });
    Ok(AxumJson(filter_connected_clients(clients, &query)?))
}

fn validate_discovered_client_id(client_id: &str) -> Result<(), (StatusCode, String)> {
    let chars = client_id.chars().count();
    if chars == 0 || chars > 256 || client_id.chars().any(|ch| ch.is_control()) {
        return Err((StatusCode::BAD_REQUEST, "invalid client identifier".to_string()));
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub(crate) struct DiscoveredClientsResponse {
    clients: Vec<crate::discovery::DiscoveredClientInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ca_sha256: Option<String>,
}

/// Active unadopted players heard on UDP 3911. Requires `manage_clients`.
pub(crate) async fn list_discovered_clients(
    State(state): State<RuntimeState>,
) -> Result<AxumJson<DiscoveredClientsResponse>, (StatusCode, String)> {
    let repository = state.client_repository();
    let mut visible = Vec::new();
    for client in state.discovered_clients().list_visible() {
        match repository.client_exists(&client.client_id).await {
            Ok(true) => continue,
            Ok(false) => visible.push(client),
            Err(_) => return Err(internal_server_error()),
        }
    }
    Ok(AxumJson(DiscoveredClientsResponse {
        clients: visible,
        ca_sha256: state.adoption().ca_sha256(),
    }))
}

/// Hide a discovered player until its announcement entry expires.
pub(crate) async fn dismiss_discovered_client(
    State(state): State<RuntimeState>,
    Path(client_id): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_discovered_client_id(&client_id)?;
    if !state.discovered_clients().dismiss(&client_id) {
        return Err((StatusCode::NOT_FOUND, "discovered client not found".to_string()));
    }
    Ok(AxumJson(serde_json::json!({
        "ok": true,
        "client_id": client_id,
        "dismissed": true
    })))
}

#[derive(Debug, Deserialize)]
pub(crate) struct DiscoveredAdoptRequest {
    pairing_code: String,
    #[serde(default)]
    site: Option<String>,
    #[serde(default)]
    building: Option<String>,
}

fn adopt_error_status(error: &crate::adoption::AdoptionError) -> StatusCode {
    match error {
        crate::adoption::AdoptionError::InvalidCode
        | crate::adoption::AdoptionError::ConfirmFailed
        | crate::adoption::AdoptionError::InvalidPayload(_)
        | crate::adoption::AdoptionError::BadShare
        | crate::adoption::AdoptionError::Protocol(_)
        | crate::adoption::AdoptionError::ClientIdMismatch
        | crate::adoption::AdoptionError::FingerprintMismatch
        | crate::adoption::AdoptionError::NoServerUrl
        | crate::adoption::AdoptionError::MissingCa => StatusCode::BAD_REQUEST,
        crate::adoption::AdoptionError::Busy | crate::adoption::AdoptionError::AlreadyAdopted => {
            StatusCode::CONFLICT
        }
        crate::adoption::AdoptionError::Paused => StatusCode::LOCKED,
        crate::adoption::AdoptionError::Unreachable(_) => StatusCode::BAD_GATEWAY,
    }
}

fn adopt_audit_detail(
    detail: &str,
    site: Option<&str>,
    building: Option<&str>,
) -> String {
    let mut parts = vec![detail.to_string()];
    if let Some(site) = site.filter(|value| !value.is_empty()) {
        parts.push(format!("site={site}"));
    }
    if let Some(building) = building.filter(|value| !value.is_empty()) {
        parts.push(format!("building={building}"));
    }
    parts.join(" ")
}

async fn record_adopt_audit(
    repository: &ClientRepository,
    principal: &crate::middleware::AuthenticatedPrincipal,
    client_id: &str,
    outcome: &str,
    detail: &str,
) {
    record_adopt_audit_with_tags(repository, principal, client_id, outcome, detail, None, None)
        .await;
}

async fn record_adopt_audit_with_tags(
    repository: &ClientRepository,
    principal: &crate::middleware::AuthenticatedPrincipal,
    client_id: &str,
    outcome: &str,
    detail: &str,
    site: Option<&str>,
    building: Option<&str>,
) {
    let detail = adopt_audit_detail(detail, site, building);
    let _ = repository
        .record_audit_event(
            Some(&principal.username),
            Some(&principal.role),
            "discovered_client_adopt",
            Some(client_id),
            outcome,
            Some(&detail),
            &Utc::now().to_rfc3339(),
        )
        .await;
}

/// Server-initiated PAKE adoption of a discovered player. Requires `manage_clients`.
pub(crate) async fn adopt_discovered_client(
    State(state): State<RuntimeState>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(client_id): Path<String>,
    Json(payload): Json<DiscoveredAdoptRequest>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_discovered_client_id(&client_id)?;
    if crate::maintenance::is_read_only() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "maintenance_read_only".to_string(),
        ));
    }
    let repository = state.client_repository();
    if !crate::adoption::valid_pairing_code(&payload.pairing_code) {
        record_adopt_audit(
            &repository,
            &principal,
            &client_id,
            "failure",
            "invalid_code",
        )
        .await;
        return Err((
            StatusCode::BAD_REQUEST,
            "pairing code must be 6 digits".to_string(),
        ));
    }
    let site = match normalize_client_site_tag(payload.site.as_deref(), "site") {
        Ok(value) => value,
        Err(error) => {
            record_adopt_audit(
                &repository,
                &principal,
                &client_id,
                "failure",
                "invalid_site",
            )
            .await;
            return Err(error);
        }
    };
    let building = match normalize_client_site_tag(payload.building.as_deref(), "building") {
        Ok(value) => value,
        Err(error) => {
            record_adopt_audit(
                &repository,
                &principal,
                &client_id,
                "failure",
                "invalid_building",
            )
            .await;
            return Err(error);
        }
    };
    if let Err(retry_after) = state
        .adoption()
        .limiter
        .check(&principal.username, &client_id)
    {
        record_adopt_audit(
            &repository,
            &principal,
            &client_id,
            "failure",
            "rate_limited",
        )
        .await;
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            format!("adoption rate limit exceeded; retry after {retry_after}s"),
        ));
    }
    match repository.client_exists(&client_id).await {
        Ok(true) => {
            record_adopt_audit(
                &repository,
                &principal,
                &client_id,
                "failure",
                "already_registered",
            )
            .await;
            return Err((
                StatusCode::CONFLICT,
                "client is already registered".to_string(),
            ));
        }
        Ok(false) => {}
        Err(_) => return Err(internal_server_error()),
    }
    let Some(discovered) = state.discovered_clients().get(&client_id) else {
        record_adopt_audit(
            &repository,
            &principal,
            &client_id,
            "failure",
            "not_found",
        )
        .await;
        return Err((
            StatusCode::NOT_FOUND,
            "discovered client not found".to_string(),
        ));
    };
    let player_ip: std::net::IpAddr = discovered.ip.parse().map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "discovered client address is invalid".to_string(),
        )
    })?;
    let mut adoption_payload = match crate::adoption::build_adoption_payload(
        &state.adoption().config(),
        player_ip,
    ) {
        Ok(value) => value,
        Err(error) => {
            record_adopt_audit(
                &repository,
                &principal,
                &client_id,
                "failure",
                error.code(),
            )
            .await;
            return Err((adopt_error_status(&error), error.message()));
        }
    };
    let hook_servers = state.cluster_hooks().adoption_servers(
        &client_id,
        site.as_deref(),
        building.as_deref(),
        &adoption_payload.servers,
    );
    adoption_payload.servers = crate::adoption::derive_adoption_servers(
        &adoption_payload.server_url,
        &[],
        hook_servers,
    );
    adoption_payload.site = site.clone();
    adoption_payload.building = building.clone();
    let target = crate::adoption::AdoptionTarget {
        client_id: discovered.client_id.clone(),
        ip: player_ip,
        adoption_port: discovered.adoption_port,
        pubkey_fingerprint: discovered.pubkey_fingerprint.clone(),
    };
    match crate::adoption::adopt_player(&target, &payload.pairing_code, &adoption_payload).await {
        Ok(success) => {
            state.adoption().pending.record_with_tags(
                &success.client_id,
                crate::adoption::PendingAdoption {
                    site: site.clone(),
                    building: building.clone(),
                },
            );
            let _ = state.discovered_clients().dismiss(&success.client_id);
            record_adopt_audit_with_tags(
                &repository,
                &principal,
                &success.client_id,
                "success",
                "adopted",
                site.as_deref(),
                building.as_deref(),
            )
            .await;
            Ok(AxumJson(serde_json::json!({
                "ok": true,
                "client_id": success.client_id,
                "status": "waiting_for_checkin",
                "server_url": adoption_payload.server_url,
                "servers": adoption_payload.servers,
                "site": site,
                "building": building,
            })))
        }
        Err(error) => {
            record_adopt_audit(
                &repository,
                &principal,
                &client_id,
                "failure",
                error.code(),
            )
            .await;
            Err((adopt_error_status(&error), error.message()))
        }
    }
}

async fn search_connected_clients(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    Query(query): Query<ClientListQuery>,
) -> Result<AxumJson<Vec<ConnectedClientInfo>>, (StatusCode, String)> {
    let _ = refresh_checkin_policy(&repository).await;
    let rows = repository.list_registered_clients().await.unwrap_or_default();
    let mut clients = collect_connected_clients_from_rows(rows, true);
    crate::client_updates::attach_update_rings(&repository, &mut clients).await;
    crate::client_updates::attach_last_update_results(&repository, &mut clients).await;
    crate::prefetch::attach_prefetch_status(&repository, &mut clients).await;
    let filter = crate::scope::filter_from_principal(
        &repository,
        principal.as_ref().map(|Extension(p)| p),
    )
    .await?;
    clients.retain(|client| {
        filter.allows_client(&client.id, client.site.as_deref(), client.building.as_deref())
    });
    Ok(AxumJson(filter_connected_clients(clients, &query)?))
}

#[derive(Debug, Deserialize)]
struct ClientAssignmentRequest {
    layout_id: Option<String>,
}

async fn get_client_assignment(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    let layout_id = repository
        .get_client_assignment(&id)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(
        serde_json::json!({ "client_id": id, "layout_id": layout_id }),
    ))
}

async fn set_client_assignment(
    State(repository): State<ClientRepository>,
    principal: Option<Extension<crate::middleware::AuthenticatedPrincipal>>,
    Path(id): Path<String>,
    Json(payload): Json<ClientAssignmentRequest>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    crate::scope::require_client_in_scope(
        &repository,
        principal.as_ref().map(|Extension(p)| p),
        &id,
    )
    .await?;
    validate_optional_layout_id(payload.layout_id.as_deref())?;
    reject_label_layout_id(&repository, payload.layout_id.as_deref()).await?;
    repository
        .set_client_assignment(&id, payload.layout_id.as_deref())
        .await
        .map_err(|_| internal_server_error())?;
    crate::pg_notify::invalidate_client(&id).await;
    let layout_id = repository
        .get_client_assignment(&id)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(
        serde_json::json!({ "client_id": id, "layout_id": layout_id }),
    ))
}

#[derive(Debug, Deserialize)]
struct ClientDisplayCountRequest {
    max_displays: Option<i64>,
}

async fn set_client_display_count(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    Json(payload): Json<ClientDisplayCountRequest>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    let Some((installer, active)) = repository
        .set_client_display_count(&id, payload.max_displays)
        .await
        .map_err(|_| internal_server_error())?
    else {
        return Err((StatusCode::NOT_FOUND, "client not found".to_string()));
    };
    let command_payload = serde_json::json!({"max_displays": active});
    let queued = queue_repository_command(
        &repository,
        &id,
        "set_display_count",
        Some(&command_payload),
        Some("web-ui"),
    )
    .await
    .map_err(command_queue_http_error)?;
    Ok(AxumJson(serde_json::json!({
        "client_id": id,
        "installer_detected_max_displays": installer,
        "max_displays": active,
        "active_max_displays": active,
        "queued_command": queued,
    })))
}

#[derive(Debug, Deserialize)]
struct ClientThemeRequest {
    theme: String,
}

#[derive(Debug, Deserialize)]
struct ClientTouchBindingRequest {
    #[serde(default)]
    device_path: Option<String>,
    #[serde(default)]
    device_name: Option<String>,
    #[serde(default)]
    target_display_indexes: Vec<i64>,
    #[serde(default)]
    allow_joined_displays: bool,
}

const MAX_CLIENT_TOUCH_TARGET_INDEXES: usize = 64;

fn validate_client_touch_text(
    value: Option<&str>,
    max_bytes: usize,
) -> Result<(), (StatusCode, String)> {
    if value.is_some_and(|text| text.len() > max_bytes || text.chars().any(|character| character.is_control())) {
        return Err((StatusCode::BAD_REQUEST, "invalid touch binding text".to_string()));
    }
    Ok(())
}

fn validate_client_touch_target_count(count: usize) -> Result<(), (StatusCode, String)> {
    if count > MAX_CLIENT_TOUCH_TARGET_INDEXES {
        return Err((
            StatusCode::BAD_REQUEST,
            "too many touch target displays".to_string(),
        ));
    }
    Ok(())
}

async fn set_client_touch_binding(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    Json(payload): Json<ClientTouchBindingRequest>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    validate_client_touch_text(payload.device_path.as_deref(), 4_096)?;
    validate_client_touch_text(payload.device_name.as_deref(), 256)?;
    validate_client_touch_target_count(payload.target_display_indexes.len())?;
    let mut indexes: Vec<i64> = payload
        .target_display_indexes
        .iter()
        .filter_map(|v| if (0..=3).contains(v) { Some(*v) } else { None })
        .collect();
    indexes.sort_unstable();
    indexes.dedup();
    if indexes.is_empty() {
        indexes.push(0);
    }
    if payload.allow_joined_displays {
        indexes.truncate(2);
        if indexes.len() != 2 {
            return Err((
                StatusCode::BAD_REQUEST,
                "joined/tiled touch mode requires two distinct display indexes".to_string(),
            ));
        }
    } else {
        indexes.truncate(1);
    }
    if !repository
        .client_exists(&id)
        .await
        .map_err(|_| internal_server_error())?
    {
        return Err((StatusCode::NOT_FOUND, "client not found".to_string()));
    }
    let command_payload = serde_json::json!({
        "device_path": payload.device_path,
        "device_name": payload.device_name,
        "target_display_indexes": indexes,
        "allow_joined_displays": payload.allow_joined_displays,
        "requested_by": "web-ui",
    });
    let binding_json = serde_json::to_string(&command_payload).unwrap_or_default();
    repository
        .set_client_touch_binding(&id, &binding_json)
        .await
        .map_err(|_| internal_server_error())?;
    let queued = queue_repository_command(
        &repository,
        &id,
        "set_touch_binding",
        Some(&command_payload),
        Some("web-ui"),
    )
    .await
    .map_err(command_queue_http_error)?;
    Ok(AxumJson(serde_json::json!({
        "client_id": id,
        "touch_binding": command_payload,
        "queued_command": queued,
    })))
}


fn validate_client_theme(theme: &str) -> Result<(), (StatusCode, String)> {
    if matches!(theme, "default" | "light" | "classic") {
        Ok(())
    } else {
        Err((StatusCode::BAD_REQUEST, "invalid client theme".to_string()))
    }
}

/// Maximum length of a client `site` or `building` tag after trimming.
pub(crate) const MAX_CLIENT_SITE_TAG_CHARS: usize = 64;

/// Trim a tag, treat blank as unset, and reject control characters or overlong values.
pub(crate) fn normalize_client_site_tag(
    value: Option<&str>,
    field: &str,
) -> Result<Option<String>, (StatusCode, String)> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(|ch| ch.is_control()) {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("{field} cannot contain control characters"),
        ));
    }
    if trimmed.chars().count() > MAX_CLIENT_SITE_TAG_CHARS {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("{field} must be at most {MAX_CLIENT_SITE_TAG_CHARS} characters"),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

/// Heartbeat site hints that fail validation are ignored so check-in stays up.
fn normalize_optional_client_site_hint(value: Option<&str>) -> Option<String> {
    normalize_client_site_tag(value, "site").ok().flatten()
}

fn query_site_filter(
    value: Option<&str>,
    field: &str,
) -> Result<Option<String>, (StatusCode, String)> {
    match value {
        None => Ok(None),
        Some(raw) if raw.trim().is_empty() => Ok(None),
        Some(raw) => normalize_client_site_tag(Some(raw), field),
    }
}

fn filter_connected_clients(
    clients: Vec<ConnectedClientInfo>,
    query: &ClientListQuery,
) -> Result<Vec<ConnectedClientInfo>, (StatusCode, String)> {
    let site = query_site_filter(query.site.as_deref(), "site")?;
    let building = query_site_filter(query.building.as_deref(), "building")?;
    if site.is_none() && building.is_none() {
        return Ok(clients);
    }
    Ok(clients
        .into_iter()
        .filter(|client| {
            site.as_ref()
                .map(|wanted| client.site.as_deref() == Some(wanted.as_str()))
                .unwrap_or(true)
                && building
                    .as_ref()
                    .map(|wanted| client.building.as_deref() == Some(wanted.as_str()))
                    .unwrap_or(true)
        })
        .collect())
}

fn deserialize_present_json_value<'de, D>(
    deserializer: D,
) -> Result<Option<serde_json::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    serde_json::Value::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize)]
struct ClientSiteTagsRequest {
    #[serde(default, deserialize_with = "deserialize_present_json_value")]
    site: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "deserialize_present_json_value")]
    building: Option<serde_json::Value>,
}

fn site_tag_from_json(
    value: Option<&serde_json::Value>,
    field: &str,
) -> Result<Option<Option<String>>, (StatusCode, String)> {
    match value {
        None => Ok(None),
        Some(serde_json::Value::Null) => Ok(Some(None)),
        Some(serde_json::Value::String(text)) => {
            Ok(Some(normalize_client_site_tag(Some(text), field)?))
        }
        Some(_) => Err((
            StatusCode::BAD_REQUEST,
            format!("{field} must be a string or null"),
        )),
    }
}

async fn set_client_site_tags(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
    Json(payload): Json<ClientSiteTagsRequest>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    if payload.site.is_none() && payload.building.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            "site or building is required".to_string(),
        ));
    }
    let current = repository
        .get_client_site_tags(&id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "client not found".to_string()))?;
    let site = match site_tag_from_json(payload.site.as_ref(), "site")? {
        Some(value) => value,
        None => current.0,
    };
    let building = match site_tag_from_json(payload.building.as_ref(), "building")? {
        Some(value) => value,
        None => current.1,
    };
    let updated = repository
        .set_client_site_tags(&id, site.as_deref(), building.as_deref())
        .await
        .map_err(|_| internal_server_error())?;
    if !updated {
        return Err((StatusCode::NOT_FOUND, "client not found".to_string()));
    }
    let now = Utc::now().to_rfc3339();
    let detail = format!(
        "site={} building={}",
        site.as_deref().unwrap_or(""),
        building.as_deref().unwrap_or("")
    );
    let _ = repository
        .record_audit_event(
            Some(&principal.username),
            Some(&principal.role),
            "client_site_tags",
            Some(&id),
            "success",
            Some(&detail),
            &now,
        )
        .await;
    crate::pg_notify::invalidate_client(&id).await;
    Ok(AxumJson(serde_json::json!({
        "client_id": id,
        "site": site,
        "building": building,
    })))
}

async fn set_client_theme(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    Json(payload): Json<ClientThemeRequest>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    validate_client_theme(&payload.theme)?;
    let updated = repository
        .set_client_theme(&id, &payload.theme)
        .await
        .map_err(|_| internal_server_error())?;
    if !updated {
        return Err((StatusCode::NOT_FOUND, "client not found".to_string()));
    }
    crate::pg_notify::invalidate_client(&id).await;
    Ok(AxumJson(serde_json::json!({
        "client_id": id,
        "theme": payload.theme,
    })))
}

async fn get_client_admin_users(
    State(repository): State<ClientRepository>,
    Extension(auth): Extension<crate::auth::AuthState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    // This route remains reachable by the player heartbeat, but it is not
    // public: an enrolled client credential or an authenticated admin session
    // is required. The repository intentionally returns metadata only.
    require_client_or_admin(&repository, &auth, &id, &headers).await?;
    let Some((enrolled, users)) = repository
        .list_client_admin_users(&id)
        .await
        .map_err(|_| internal_server_error())?
    else {
        return Err((StatusCode::NOT_FOUND, "client not enrolled".to_string()));
    };
    if !enrolled {
        return Err((StatusCode::FORBIDDEN, "client not enrolled".to_string()));
    }
    let users: Vec<serde_json::Value> = users
        .into_iter()
        .map(|user| serde_json::json!({
            "username": user.username,
            "display_name": user.display_name,
            "role": user.role,
        }))
        .collect();
    Ok(AxumJson(serde_json::json!({
        "synced_at": Utc::now().to_rfc3339(),
        "source": "server_users",
        "users": users,
    })))
}

async fn get_client_addons(
    State(repository): State<ClientRepository>,
    Extension(auth): Extension<crate::auth::AuthState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_client_or_admin(&repository, &auth, &id, &headers).await?;
    let addons = crate::addons::enabled_client_extensions().map_err(addon_error_response)?;
    let store = crate::state_store::StateStore::new(repository.postgres_store());
    let status = crate::addons::load_client_status(&store, &id)
        .await
        .map_err(addon_error_response)?;
    Ok(AxumJson(serde_json::json!({
        "client_id": id,
        "client_api_version": "1",
        "addons": addons,
        "status": status,
    })))
}

async fn post_client_addon_status(
    State(repository): State<ClientRepository>,
    Extension(auth): Extension<crate::auth::AuthState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(report): Json<ClientAddonStatusReport>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_client_or_admin(&repository, &auth, &id, &headers).await?;
    let store = crate::state_store::StateStore::new(repository.postgres_store());
    crate::addons::save_client_status(&store, &id, report)
        .await
        .map_err(addon_error_response)?;
    Ok(AxumJson(serde_json::json!({"client_id": id, "saved": true})))
}

async fn get_client_addon_package(
    State(repository): State<ClientRepository>,
    Extension(auth): Extension<crate::auth::AuthState>,
    headers: HeaderMap,
    Path((id, addon_id)): Path<(String, String)>,
) -> Result<Response, (StatusCode, String)> {
    require_client_or_admin(&repository, &auth, &id, &headers).await?;
    let package = crate::addons::client_package(&addon_id).map_err(addon_error_response)?;
    let mut response = Response::new(package.into());
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/gzip"),
    );
    response.headers_mut().insert(
        axum::http::header::CONTENT_DISPOSITION,
        axum::http::HeaderValue::from_static("attachment; filename=addon.tar.gz"),
    );
    Ok(response)
}

fn cached_config_http_response(
    headers: &HeaderMap,
    entry: &crate::response_cache::CachedResponse,
    policy: &crate::checkin::CheckinPolicy,
) -> Result<Response, (StatusCode, String)> {
    if crate::response_cache::request_matches(headers, &entry.etag) {
        return Ok(crate::response_cache::not_modified(&entry.etag));
    }
    let emergency_active = crate::emergency::payload_emergency_active(&entry.canonical_bytes);
    let body = crate::response_cache::config_body_from_canonical(
        &entry.canonical_bytes,
        &Utc::now().to_rfc3339(),
        crate::emergency::next_checkin_for_emergency(policy, emergency_active),
    )
    .map_err(|_| internal_server_error())?;
    Ok(crate::response_cache::json_bytes_response(body, &entry.etag))
}

async fn get_client_config(
    State(repository): State<ClientRepository>,
    Extension(auth): Extension<crate::auth::AuthState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, (StatusCode, String)> {
    require_client_or_admin(&repository, &auth, &id, &headers).await?;
    let cache_key = crate::response_cache::CacheKey::ClientConfig {
        client_id: id.clone(),
    };
    if let Some(entry) = crate::response_cache::lookup(&cache_key) {
        return cached_config_http_response(&headers, &entry, &crate::checkin::cached_policy());
    }
    let resolved = resolve_player_content(&repository, &id, None, false)
        .await
        .map_err(|_| internal_server_error())?;
    let layout_id = resolved.layout_id.clone();
    let theme = repository
        .get_client_theme(&id)
        .await
        .map_err(|_| internal_server_error())?;
    let policy = refresh_checkin_policy(&repository).await;
    let mut payload = serde_json::json!({
        "client_id": id,
        "assigned_layout_id": layout_id,
        "theme": theme,
        "layout": serde_json::Value::Null,
        "sync_interval_seconds": 30,
        "next_checkin_seconds": policy.next_checkin_seconds(),
        "server_time": Utc::now().to_rfc3339(),
    });
    insert_next_change_at(&mut payload, resolved.next_change_at.clone());
    insert_watchdog_config_hints(&repository, &id, 0, &resolved, false, &mut payload)
        .await
        .map_err(|_| internal_server_error())?;
    if let Err(error) = crate::prefetch::insert_prefetch_fields(&repository, &id, 0, &mut payload).await
    {
        log::warn!("prefetch manifest for client {id} display 0 failed: {error}");
    }
    if let Err(error) = crate::emergency::insert_emergency_field(&repository, &id, None, &mut payload).await
    {
        log::warn!("emergency payload for client {id} failed: {error}");
        if let Some(object) = payload.as_object_mut() {
            object.insert("emergency".to_string(), serde_json::Value::Null);
        }
    }
    let layout = resolved
        .layout
        .map(serde_json::to_value)
        .transpose()
        .map_err(|_| internal_server_error())?;
    if let Some(object) = payload.as_object_mut() {
        object.insert("layout".to_string(), layout.unwrap_or(serde_json::Value::Null));
    }
    let canonical = crate::response_cache::canonical_config_bytes(&payload)
        .map_err(|_| internal_server_error())?;
    let entry = crate::response_cache::store_canonical(
        cache_key,
        canonical,
        Some(id.clone()),
        layout_id.clone(),
        None,
    );
    cached_config_http_response(&headers, &entry, &policy)
}

async fn get_client_update_check(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    Query(query): Query<ClientUpdateCheckQuery>,
    headers: HeaderMap,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_client_command_token(&repository, &id, &headers).await?;
    let current = query.current_sha256.as_deref().unwrap_or("");
    let client_version = query.current_version.as_deref().filter(|value| {
        value.len() <= 64 && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
    });
    if !current.is_empty()
        && (current.len() != 64
            || !current
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err((StatusCode::BAD_REQUEST, "current_sha256 must be a 64-character hexadecimal digest".to_string()));
    }

    let payload = crate::client_updates::update_check_payload(
        &repository,
        &id,
        current,
        client_version,
    )
    .await?;
    Ok(AxumJson(payload))
}

#[derive(Debug, Deserialize)]
struct BulkAssignRequest {
    client_ids: Vec<String>,
    layout_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct BulkAssignResult {
    updated: usize,
    client_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
struct NudgeResponse {
    client_id: String,
    requested_at: String,
    layout_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct ObservedLayout {
    layout_id: String,
    revision: i64,
    observed_at: String,
}

#[derive(Debug, Default)]
struct NudgeRegistry {
    last_nudge: Mutex<HashMap<String, (String, Option<String>)>>,
    observed_layouts: Mutex<HashMap<String, ObservedLayout>>,
}

static NUDGE_REGISTRY: std::sync::OnceLock<NudgeRegistry> = std::sync::OnceLock::new();


fn nudge_registry() -> &'static NudgeRegistry {
    NUDGE_REGISTRY.get_or_init(NudgeRegistry::default)
}

async fn bulk_assign_clients(
    State(repository): State<ClientRepository>,
    Json(payload): Json<BulkAssignRequest>,
) -> Result<AxumJson<BulkAssignResult>, (StatusCode, String)> {
    validate_bulk_command_client_ids(&payload.client_ids)?;
    validate_optional_layout_id(payload.layout_id.as_deref())?;
    reject_label_layout_id(&repository, payload.layout_id.as_deref()).await?;
    let updated = repository
        .bulk_set_client_assignment(&payload.client_ids, payload.layout_id.as_deref())
        .await
        .map_err(|_| internal_server_error())?;
    for client_id in &payload.client_ids {
        crate::pg_notify::invalidate_client(client_id).await;
    }
    Ok(AxumJson(BulkAssignResult {
        updated,
        client_ids: payload.client_ids,
    }))
}

#[derive(Debug, Serialize)]
struct DeleteClientResponse {
    deleted: bool,
    client_id: String,
}

#[derive(Debug, Serialize)]
struct HeartbeatRecord {
    recorded_at: String,
    cpu_usage: Option<f64>,
    cpu_temp: Option<f64>,
    memory_used: Option<i64>,
    memory_total: Option<i64>,
    disk_used: Option<i64>,
    disk_total: Option<i64>,
    uptime_seconds: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
struct ClientHistoryQuery {
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct CommandRequest {
    action: String,
    #[serde(default)]
    payload: Option<serde_json::Value>,
    /// Optional lifetime in seconds. Immediate actions default to 180s; `update_client` defaults to 7 days.
    #[serde(default)]
    ttl_seconds: Option<i64>,
    /// Accepted for compatibility with older UIs and ignored: the server records the authenticated user.
    #[serde(default, rename = "requested_by")]
    _requested_by: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
pub(crate) struct CommandRecord {
    client_id: String,
    action: String,
    payload: Option<serde_json::Value>,
    requested_at: String,
    requested_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ClientUpdateCheckQuery {
    current_sha256: Option<String>,
    /// The client's installed release (`0.1.13-rc.3`), sent by 0.1.13-rc.3+ updaters.
    current_version: Option<String>,
}

/// Does a client need the installer this server serves?  The digest is the exact test (any difference means a
/// different build), but a client that already runs a *newer* release than the server's must not be walked back
/// by a server that is behind it; the comparison is full SemVer, so `0.1.13-rc.2 < 0.1.13-rc.3 < 0.1.13`.
pub(crate) fn client_update_required(current_sha256: &str, served_sha256: &str, client_version: Option<&str>, server_release: &str) -> bool {
    if current_sha256 == served_sha256 {
        return false;
    }
    !matches!(
        client_version.and_then(|client| crate::version::is_newer_release_than(client, server_release)),
        Some(true)
    )
}

const CLIENT_COMMAND_TTL_SECS: i64 = 180;
const UPDATE_CLIENT_COMMAND_TTL_SECS: i64 = 7 * 24 * 3600;
const MAX_CLIENT_COMMAND_TTL_SECS: i64 = 7 * 24 * 3600;
const MAX_CLIENT_COMMAND_PAYLOAD_BYTES: usize = 64 * 1024;
const MAX_CLIENT_COMMAND_HISTORY: i64 = 50;

const ALLOWED_CLIENT_COMMAND_ACTIONS: &[&str] = &[
    "restart_renderer",
    "restart_kiosk",
    "restart_kiosk_display",
    "reload_layout",
    "refresh_cache",
    "pull_logs",
    "clear_cache",
    "update_client",
    "set_display_count",
    "set_touch_binding",
    "bluetooth_scan",
    "bluetooth_connect",
    "audio_list",
    "audio_set_default",
    "audio_set_volume",
    "restart_client",
    "start_display_preview",
    "stop_display_preview",
    "ddc_set",
    "display_settings",
    "display_power",
    "cec_send",
    "ir_send",
    "client_service_status",
    "client_service_rollback_request",
    "client_service_transcribe_request",
];

const CLIENT_SERVICE_IDENTIFIER_MAX_BYTES: usize = 128;
const CLIENT_SERVICE_STATUS_IDENTIFIER_MAX_BYTES: usize = 64;
const CLIENT_SERVICE_STATUS_REQUEST_MAX_BYTES: usize = 80;
const CLIENT_SERVICE_TRANSCRIBE_IDENTIFIER_MAX_BYTES: usize = 64;
const CLIENT_SERVICE_TRANSCRIBE_UNSAFE_MARKERS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "credential",
    "bearer",
    "api-key",
    "api_key",
    "apikey",
];
const CLIENT_SERVICE_REQUEST_ID_MAX_BYTES: usize = 128;
const CLIENT_SERVICE_TRANSCRIBE_ENVELOPE_MAX_BYTES: usize = 512;
const CLIENT_SERVICE_REASON_MAX_BYTES: usize = 256;

fn validate_client_service_identifier(value: &str, field: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > CLIENT_SERVICE_IDENTIFIER_MAX_BYTES
        || !value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
        })
    {
        return Err(format!("{field} is invalid or exceeds its bound"));
    }
    Ok(())
}

fn transcription_identifier_contains_unsafe_marker(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    CLIENT_SERVICE_TRANSCRIBE_UNSAFE_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

fn validate_client_service_transcription_identifier(
    value: &str,
    field: &str,
) -> Result<(), String> {
    validate_client_service_identifier(value, field)?;
    if value.len() > CLIENT_SERVICE_TRANSCRIBE_IDENTIFIER_MAX_BYTES
        || transcription_identifier_contains_unsafe_marker(value)
    {
        return Err(format!("{field} is invalid or exceeds its bound"));
    }
    Ok(())
}

fn validate_client_service_status_identifier(value: &str, field: &str) -> Result<(), String> {
    validate_client_service_identifier(value, field)?;
    let valid_shape = value.bytes().enumerate().all(|(index, byte)| {
        byte.is_ascii_lowercase()
            || byte.is_ascii_digit()
            || (index > 0 && matches!(byte, b'.' | b'_' | b'-'))
    });
    if value.len() > CLIENT_SERVICE_STATUS_IDENTIFIER_MAX_BYTES
        || transcription_identifier_contains_unsafe_marker(value)
        || !value
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        || !valid_shape
    {
        return Err(format!("{field} is invalid or exceeds its bound"));
    }
    Ok(())
}

fn validate_client_service_payload(
    action: &str,
    payload: Option<&serde_json::Value>,
) -> Result<(), String> {
    let Some(value) = payload else {
        if matches!(action, "client_service_status" | "client_service_rollback_request" | "client_service_transcribe_request") {
            return Err("client service request payload is required".to_string());
        }
        return Ok(());
    };
    let object = value
        .as_object()
        .ok_or_else(|| "client service payload must be a JSON object".to_string())?;
    let allowed = match action {
        "client_service_status" => &["service_id"][..],
        "client_service_rollback_request" => {
            &["service_id", "activation_id", "target_version", "reason"][..]
        }
        "client_service_transcribe_request" => {
            &["service_id", "request_id", "push_to_talk"][..]
        }
        _ => return Ok(()),
    };
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err("client service payload contains an unsupported field".to_string());
    }
    if action == "client_service_status"
        && serde_json::to_vec(value)
            .map_err(|_| "client service status request could not be serialized".to_string())?
            .len()
            > CLIENT_SERVICE_STATUS_REQUEST_MAX_BYTES
    {
        return Err(format!(
            "client service status request exceeds {} bytes",
            CLIENT_SERVICE_STATUS_REQUEST_MAX_BYTES
        ));
    }
    let required = if action == "client_service_status" {
        &["service_id"][..]
    } else if action == "client_service_rollback_request" {
        &["service_id", "activation_id"][..]
    } else if action == "client_service_transcribe_request" {
        &["service_id", "request_id", "push_to_talk"][..]
    } else {
        &[][..]
    };
    for field in required {
        if !object.contains_key(*field) {
            return Err(format!("client service payload is missing {field}"));
        }
    }
    for field in ["service_id", "activation_id", "target_version", "request_id"] {
        if let Some(value) = object.get(field) {
            let value = value
                .as_str()
                .ok_or_else(|| format!("client service {field} must be a string"))?;
            if field == "request_id" {
                if value.is_empty()
                    || value.len() > CLIENT_SERVICE_REQUEST_ID_MAX_BYTES
                    || !value.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
                    })
                    || transcription_identifier_contains_unsafe_marker(value)
                {
                    return Err(format!("{field} is invalid or exceeds its bound"));
                }
            } else if action == "client_service_status" && field == "service_id" {
                validate_client_service_status_identifier(value, field)?;
            } else if action == "client_service_transcribe_request" && field == "service_id" {
                validate_client_service_transcription_identifier(value, field)?;
            } else {
                validate_client_service_identifier(value, field)?;
            }
        }
    }
    if action == "client_service_transcribe_request"
        && !object
            .get("push_to_talk")
            .is_some_and(|value| value == &serde_json::Value::Bool(true))
    {
        return Err("client service push_to_talk must be true".to_string());
    }
    if action == "client_service_transcribe_request"
        && serde_json::to_vec(value)
            .map_err(|_| "client service payload could not be serialized".to_string())?
            .len()
            > CLIENT_SERVICE_TRANSCRIBE_ENVELOPE_MAX_BYTES
    {
        return Err(format!(
            "client service transcribe request exceeds {} bytes",
            CLIENT_SERVICE_TRANSCRIBE_ENVELOPE_MAX_BYTES
        ));
    }
    if let Some(reason) = object.get("reason") {
        let reason = reason
            .as_str()
            .ok_or_else(|| "client service reason must be a string".to_string())?;
        if reason.is_empty()
            || reason.len() > CLIENT_SERVICE_REASON_MAX_BYTES
            || reason.chars().any(|character| character.is_control())
        {
            return Err("client service reason is invalid or exceeds its bound".to_string());
        }
    }
    Ok(())
}

fn validate_client_command_action(action: &str) -> Result<(), String> {
    if action.len() > 64 {
        return Err("unsupported client command action".to_string());
    }
    if !ALLOWED_CLIENT_COMMAND_ACTIONS.contains(&action) {
        return Err(format!("unsupported client command action: {action}"));
    }
    Ok(())
}

fn validate_client_command_for_client(
    client_id: &str,
    action: &str,
    payload: Option<&serde_json::Value>,
) -> Result<(), String> {
    validate_client_command_action(action)?;
    if client_id.is_empty() || client_id.len() > 200 || client_id.chars().any(|character| character.is_control()) {
        return Err("client command client identity is invalid".to_string());
    }
    if let Some(value) = payload {
        if !value.is_object() {
            return Err("client command payload must be a JSON object".to_string());
        }
        let size = serde_json::to_vec(value)
            .map_err(|_| "client command payload could not be serialized".to_string())?
            .len();
        if size > MAX_CLIENT_COMMAND_PAYLOAD_BYTES {
            return Err(format!(
                "client command payload exceeds {} bytes",
                MAX_CLIENT_COMMAND_PAYLOAD_BYTES
            ));
        }
        if value.get("client_id").is_some() {
            return Err("client identity is bound to the command envelope".to_string());
        }
    }
    validate_client_service_payload(action, payload)
}

#[cfg(test)]
fn validate_client_command(
    action: &str,
    payload: Option<&serde_json::Value>,
) -> Result<(), String> {
    validate_client_command_action(action)?;
    if let Some(value) = payload {
        if !value.is_object() {
            return Err("client command payload must be a JSON object".to_string());
        }
        let size = serde_json::to_vec(value)
            .map_err(|_| "client command payload could not be serialized".to_string())?
            .len();
        if size > MAX_CLIENT_COMMAND_PAYLOAD_BYTES {
            return Err(format!(
                "client command payload exceeds {} bytes",
                MAX_CLIENT_COMMAND_PAYLOAD_BYTES
            ));
        }
    }
    validate_client_service_payload(action, payload)
}

#[allow(dead_code)]
fn command_is_stale(requested_at: &str) -> bool {
    chrono::DateTime::parse_from_rfc3339(requested_at)
        .map(|ts| {
            Utc::now()
                .signed_duration_since(ts.with_timezone(&Utc))
                .num_seconds()
                > CLIENT_COMMAND_TTL_SECS
        })
        .unwrap_or(false)
}

fn default_client_command_ttl_seconds(action: &str) -> i64 {
    if action == "update_client" {
        UPDATE_CLIENT_COMMAND_TTL_SECS
    } else {
        CLIENT_COMMAND_TTL_SECS
    }
}

fn resolve_client_command_ttl(action: &str, ttl_seconds: Option<i64>) -> Result<i64, String> {
    match ttl_seconds {
        Some(value) if (1..=MAX_CLIENT_COMMAND_TTL_SECS).contains(&value) => Ok(value),
        Some(_) => Err(format!(
            "ttl_seconds must be between 1 and {MAX_CLIENT_COMMAND_TTL_SECS}"
        )),
        None => Ok(default_client_command_ttl_seconds(action)),
    }
}

fn command_history_status(row: &crate::postgres::ClientCommandLogRow, now: &chrono::DateTime<Utc>) -> &'static str {
    if row.finished_at.is_some() {
        return if row.ok == Some(true) { "succeeded" } else { "failed" };
    }
    let expired = chrono::DateTime::parse_from_rfc3339(&row.expires_at)
        .map(|ts| ts.with_timezone(&Utc) <= *now)
        .unwrap_or(false);
    if expired {
        "expired"
    } else if row.delivered_at.is_some() {
        "delivered"
    } else {
        "queued"
    }
}

async fn queue_repository_command(
    repository: &ClientRepository,
    client_id: &str,
    action: &str,
    payload: Option<&serde_json::Value>,
    requested_by: Option<&str>,
) -> Result<CommandRecord, String> {
    queue_repository_command_with_ttl(repository, client_id, action, payload, requested_by, None).await
}

async fn queue_repository_command_with_ttl(
    repository: &ClientRepository,
    client_id: &str,
    action: &str,
    payload: Option<&serde_json::Value>,
    requested_by: Option<&str>,
    ttl_seconds: Option<i64>,
) -> Result<CommandRecord, String> {
    let now = Utc::now().to_rfc3339();
    if let Err(error) = validate_client_command_for_client(client_id, action, payload) {
        let _ = repository
            .record_audit_event(
                requested_by,
                None,
                "client_command_create",
                Some(client_id),
                "failure",
                Some("command rejected by server policy"),
                &now,
            )
            .await;
        return Err(error);
    }
    let ttl_seconds = match resolve_client_command_ttl(action, ttl_seconds) {
        Ok(value) => value,
        Err(error) => {
            let _ = repository
                .record_audit_event(
                    requested_by,
                    None,
                    "client_command_create",
                    Some(client_id),
                    "failure",
                    Some("command rejected by server policy"),
                    &now,
                )
                .await;
            return Err(error);
        }
    };
    let payload_str = payload.and_then(|v| serde_json::to_string(v).ok());
    let command_id = match repository
        .queue_client_command_with_ttl(
            client_id,
            action,
            payload_str.as_deref(),
            &now,
            requested_by,
            ttl_seconds,
        )
        .await
    {
        Ok(command_id) => command_id,
        Err(error) => {
        if error.strip_prefix("cooldown:").is_some() {
            let _ = repository
                .record_audit_event(
                    requested_by,
                    None,
                    "client_command_cooldown",
                    Some(client_id),
                    "failure",
                    Some("command cooldown active"),
                    &now,
                )
                .await;
        } else {
            let _ = repository
                .record_audit_event(
                    requested_by,
                    None,
                    "client_command_persist",
                    Some(client_id),
                    "failure",
                    Some("command persistence failed"),
                    &now,
                )
                .await;
        }
            return Err(error);
        }
    };
    if action == "start_display_preview" {
        let display = payload
            .and_then(|value| value.get("display_index"))
            .and_then(|value| value.as_u64())
            .unwrap_or(0) as u32;
        crate::screenshot::clear_screenshot(client_id, display).await;
    }
    let detail = format!("action={action}");
    let _ = repository
        .record_audit_event(
            requested_by,
            None,
            "client_command_persist",
            Some(client_id),
            "success",
            Some(&detail),
            &now,
        )
        .await;
    let _ = repository
        .record_audit_event(
            requested_by,
            None,
            "client_command_create",
            Some(client_id),
            "success",
            Some(&detail),
            &now,
        )
        .await;
    if matches!(action, "pull_logs" | "clear_cache" | "restart_renderer" | "restart_client") {
        let event_type = match action {
            "pull_logs" => "client_pull_logs",
            "clear_cache" => "client_clear_cache",
            "restart_renderer" => "client_restart_renderer",
            _ => "client_restart_client",
        };
        let _ = repository
            .record_audit_event(
                requested_by,
                None,
                event_type,
                Some(client_id),
                "success",
                Some(&detail),
                &now,
            )
            .await;
    }
    let expires_at = chrono::DateTime::parse_from_rfc3339(&now)
        .map(|ts| (ts.with_timezone(&Utc) + chrono::Duration::seconds(ttl_seconds)).to_rfc3339())
        .ok();
    Ok(CommandRecord {
        client_id: client_id.to_string(),
        action: action.to_string(),
        payload: payload.cloned(),
        requested_at: now,
        requested_by: requested_by.map(|s| s.to_string()),
        command_id: Some(command_id),
        expires_at,
    })
}

fn command_queue_http_error(error: String) -> (StatusCode, String) {
    if error == "command_pending" {
        return (StatusCode::CONFLICT, "A client command is already pending".to_string());
    }
    if error == "command_queue_full" {
        return (
            StatusCode::CONFLICT,
            "A client already has too many unfinished commands".to_string(),
        );
    }
    if error.starts_with("ttl_seconds must be between") {
        return (StatusCode::BAD_REQUEST, error);
    }
    if let Some(raw) = error.strip_prefix("cooldown:") {
        let retry_after = raw.parse::<u64>().unwrap_or(1).clamp(1, 86_400);
        return (
            StatusCode::TOO_MANY_REQUESTS,
            format!("client command cooldown active; retry after {retry_after} seconds"),
        );
    }
    internal_server_error()
}

fn hash_client_auth_token(token: &str) -> String {
    crate::heartbeat_buffer::hash_client_auth_token(token)
}

fn client_auth_token_matches(expected_hash: &str, supplied: &str) -> bool {
    hash_client_auth_token(supplied)
        .as_bytes()
        .ct_eq(expected_hash.as_bytes())
        .unwrap_u8()
        == 1
}

pub(crate) async fn require_client_command_token(
    repository: &ClientRepository,
    client_id: &str,
    headers: &HeaderMap,
) -> Result<(), (StatusCode, String)> {
    validate_client_identifier(client_id)?;
    let expected_hash = repository
        .get_client_auth_token_hash(client_id)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "client authentication lookup failed".to_string()))?;
    let supplied = headers
        .get("X-SCREENTRA-CLIENT-TOKEN")
        .and_then(|value| value.to_str().ok())
        .filter(|value| (32..=256).contains(&value.len()) && value.is_ascii())
        .ok_or((StatusCode::UNAUTHORIZED, "client authentication token required".to_string()))?;
    let expected_hash = expected_hash
        .ok_or((StatusCode::UNAUTHORIZED, "client authentication token required".to_string()))?;
    if !client_auth_token_matches(&expected_hash, supplied) {
        return Err((StatusCode::UNAUTHORIZED, "invalid client authentication token".to_string()));
    }
    Ok(())
}

pub(crate) fn validate_client_identifier(client_id: &str) -> Result<(), (StatusCode, String)> {
    if client_id.trim().is_empty() || client_id.len() > 128 {
        return Err((StatusCode::BAD_REQUEST, "invalid client identifier".to_string()));
    }
    Ok(())
}

/// Enrolled-client credential (or admin session) check used by the data
/// submit endpoint when no browser-player capability is present.
pub(crate) async fn require_client_or_admin_for_data(
    repository: &ClientRepository,
    auth: &crate::auth::AuthState,
    client_id: &str,
    headers: &HeaderMap,
) -> Result<(), (StatusCode, String)> {
    validate_client_identifier(client_id)?;
    require_client_or_admin(repository, auth, client_id, headers).await
}

pub(crate) async fn require_client_or_admin(
    repository: &ClientRepository,
    auth: &crate::auth::AuthState,
    client_id: &str,
    headers: &HeaderMap,
) -> Result<(), (StatusCode, String)> {
    validate_client_identifier(client_id)?;
    if let Some(token) = crate::auth::extract_token(headers) {
        if let Some(payload) = auth.token_payload(&token).await {
            let role = payload
                .get("role")
                .and_then(|value| value.as_str())
                .unwrap_or("");
            if role == "admin" {
                return Ok(());
            }
            return Err((StatusCode::FORBIDDEN, "admin authority required".to_string()));
        }
    }
    require_client_command_token(repository, client_id, headers).await
}

pub(crate) async fn require_client_or_admin_or_player(
    repository: &ClientRepository,
    auth: &crate::auth::AuthState,
    client_id: &str,
    display_index: Option<i64>,
    headers: &HeaderMap,
) -> Result<(), (StatusCode, String)> {
    validate_client_identifier(client_id)?;
    if let Some(capability) = headers
        .get("X-SCREENTRA-PLAYER-CAPABILITY")
        .and_then(|value| value.to_str().ok())
    {
        if auth.verify_player_capability(capability, client_id, display_index) {
            return Ok(());
        }
        return Err((StatusCode::UNAUTHORIZED, "invalid player capability".to_string()));
    }
    require_client_or_admin(repository, auth, client_id, headers).await
}

async fn issue_player_capability(
    State(repository): State<ClientRepository>,
    Extension(auth): Extension<crate::auth::AuthState>,
    headers: HeaderMap,
    Path((id, index)): Path<(String, i64)>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_display_index(index)?;
    require_client_or_admin(&repository, &auth, &id, &headers).await?;
    Ok(AxumJson(serde_json::json!({
        "capability": auth.issue_player_capability(&id, index),
        "expires_in": 3600,
    })))
}

async fn set_client_command(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
    Json(payload): Json<CommandRequest>,
) -> Result<AxumJson<CommandRecord>, (StatusCode, String)> {
    crate::scope::require_client_in_scope(&repository, Some(&principal), &id).await?;
    let rec = queue_repository_command_with_ttl(
        &repository,
        &id,
        &payload.action,
        payload.payload.as_ref(),
        Some(&principal.username),
        payload.ttl_seconds,
    )
    .await
    .map_err(command_queue_http_error)?;
    Ok(AxumJson(rec))
}

// TEMPORARY BRIDGE (remove in 0.1.23): pre-0.1.22-rc.25 players reject pending
// commands that include `command_id` or `expires_at`.  `clients.version` is the
// heartbeat `--version` string: installers stamp `0.1.22-rc.23` (no `v`), some
// older reports used `v0.1.20`, and missing / `unknown` / unparseable stays legacy.
fn client_supports_pending_command_identity(version: Option<&str>) -> bool {
    let Some(version) = version.map(str::trim).filter(|value| !value.is_empty()) else {
        return false;
    };
    let Some(parsed) = crate::version::SemVer::parse(version) else {
        return false;
    };
    crate::version::SemVer::parse("0.1.22-rc.25").is_some_and(|minimum| parsed >= minimum)
}

async fn get_client_command(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<AxumJson<Option<CommandRecord>>, (StatusCode, String)> {
    require_client_command_token(
        &repository,
        &id,
        &headers,
    )
    .await?;
    let now = Utc::now().to_rfc3339();
    let claimed = match repository.claim_next_client_command(&id, &now).await {
        Ok(claimed) => claimed,
        Err(_error) => {
            let _ = repository
                .record_audit_event(
                    Some(&id),
                    Some("client"),
                    "client_command_expire",
                    Some(&id),
                    "failure",
                    Some("expired command could not be cleared"),
                    &now,
                )
                .await;
            return Err(internal_server_error());
        }
    };

    if let Some(command) = claimed {
        let payload = command
            .payload
            .as_deref()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
        let mut record = CommandRecord {
            client_id: command.client_id,
            action: command.action,
            payload,
            requested_at: command.requested_at,
            requested_by: command.requested_by,
            command_id: Some(command.id),
            expires_at: Some(command.expires_at),
        };
        // TEMPORARY BRIDGE (remove in 0.1.23): omit command_id/expires_at on
        // update_client for players older than 0.1.22-rc.25 so they can accept
        // the remote upgrade.  History still records the command as usual.
        if record.action == "update_client" {
            let version = repository
                .get_registered_client(&id)
                .await
                .ok()
                .flatten()
                .and_then(|row| row.4);
            if !client_supports_pending_command_identity(version.as_deref()) {
                record.command_id = None;
                record.expires_at = None;
            }
        }
        let poll_detail = format!("action={}", record.action);
        let _ = repository
            .record_audit_event(
                Some(&record.client_id),
                Some("client"),
                "client_command_poll",
                Some(&record.client_id),
                "success",
                Some(&poll_detail),
                &now,
            )
            .await;
        let _ = repository
            .record_audit_event(
                Some(&record.client_id),
                Some("client"),
                "client_command_claim",
                Some(&record.client_id),
                "success",
                Some(&poll_detail),
                &now,
            )
            .await;
        Ok(AxumJson(Some(record)))
    } else {
        Ok(AxumJson(None))
    }
}

async fn clear_client_command(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    let rows = match repository.clear_client_command(&id).await {
        Ok(rows) => rows,
        Err(_error) => {
            let _ = repository
                .record_audit_event(
                    Some(&principal.username),
                    Some(&principal.role),
                    "client_command_clear",
                    Some(&id),
                    "failure",
                    Some("command clear failed"),
                    &Utc::now().to_rfc3339(),
                )
                .await;
            return Err(internal_server_error());
        }
    };
    let _ = repository
        .record_audit_event(
            Some(&principal.username),
            Some(&principal.role),
            "client_command_clear",
            Some(&id),
            "success",
            Some(&format!("cleared={rows}")),
            &Utc::now().to_rfc3339(),
        )
        .await;
    Ok(AxumJson(
        serde_json::json!({"cleared": rows, "client_id": id}),
    ))
}

async fn acknowledge_client_command(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    require_client_command_token(&repository, &id, &headers).await?;
    let now = Utc::now().to_rfc3339();
    let rows = match repository.ack_client_command(&id).await {
        Ok(rows) => rows,
        Err(_error) => {
            let _ = repository
                .record_audit_event(
                    Some(&id),
                    Some("client"),
                    "client_command_ack",
                    Some(&id),
                    "failure",
                    Some("command acknowledgement failed"),
                    &now,
                )
                .await;
            return Err(internal_server_error());
        }
    };
    let _ = repository
        .record_audit_event(
            Some(&id),
            Some("client"),
            "client_command_ack",
            Some(&id),
            "success",
            Some(&format!("cleared={rows}")),
            &now,
        )
        .await;
    Ok(AxumJson(
        serde_json::json!({"cleared": rows, "client_id": id}),
    ))
}

#[derive(Debug, Deserialize, Default)]
struct ClientCommandHistoryQuery {
    #[serde(default)]
    limit: Option<i64>,
}

async fn list_client_commands(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    Query(query): Query<ClientCommandHistoryQuery>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    if !repository
        .client_exists(&id)
        .await
        .map_err(|_| internal_server_error())?
    {
        return Err((StatusCode::NOT_FOUND, "client not found".to_string()));
    }
    let limit = query.limit.unwrap_or(MAX_CLIENT_COMMAND_HISTORY).clamp(1, 200);
    let rows = repository
        .list_client_command_history(&id, limit)
        .await
        .map_err(|_| internal_server_error())?;
    let now = Utc::now();
    let commands = rows
        .into_iter()
        .map(|row| {
            let status = command_history_status(&row, &now);
            let payload = row
                .payload
                .as_deref()
                .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok());
            let result = row
                .result_json
                .as_deref()
                .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok());
            serde_json::json!({
                "id": row.id,
                "client_id": row.client_id,
                "action": row.action,
                "payload": payload,
                "requested_by": row.requested_by,
                "requested_at": row.requested_at,
                "expires_at": row.expires_at,
                "delivered_at": row.delivered_at,
                "finished_at": row.finished_at,
                "ok": row.ok,
                "status": status,
                "result": result,
            })
        })
        .collect::<Vec<_>>();
    Ok(AxumJson(serde_json::json!({
        "client_id": id,
        "count": commands.len(),
        "commands": commands,
    })))
}

async fn cancel_client_command(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path((id, command_id)): Path<(String, String)>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    if command_id.trim().is_empty() || command_id.len() > 128 {
        return Err((StatusCode::BAD_REQUEST, "invalid command identifier".to_string()));
    }
    if crate::maintenance::is_read_only() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "maintenance_read_only".to_string(),
        ));
    }
    if !crate::middleware::role_has_capability(&principal.role, "manage_clients") {
        return Err((StatusCode::FORBIDDEN, "manage_clients required".to_string()));
    }
    let now = Utc::now().to_rfc3339();
    match repository
        .cancel_queued_client_command(&id, &command_id, &now)
        .await
    {
        Ok(true) => {
            let _ = repository
                .record_audit_event(
                    Some(&principal.username),
                    Some(&principal.role),
                    "client_command_cancel",
                    Some(&id),
                    "success",
                    Some("queued command cancelled"),
                    &now,
                )
                .await;
            Ok(AxumJson(serde_json::json!({
                "cancelled": true,
                "client_id": id,
                "command_id": command_id,
            })))
        }
        Ok(false) => {
            let _ = repository
                .record_audit_event(
                    Some(&principal.username),
                    Some(&principal.role),
                    "client_command_cancel",
                    Some(&id),
                    "failure",
                    Some("queued command was not cancellable"),
                    &now,
                )
                .await;
            Err((
                StatusCode::CONFLICT,
                "command is not a cancellable queued command".to_string(),
            ))
        }
        Err(_error) => {
            let _ = repository
                .record_audit_event(
                    Some(&principal.username),
                    Some(&principal.role),
                    "client_command_cancel",
                    Some(&id),
                    "failure",
                    Some("command cancel failed"),
                    &now,
                )
                .await;
            Err(internal_server_error())
        }
    }
}

#[derive(Debug, Deserialize)]
struct BulkCommandRequest {
    client_ids: Vec<String>,
    action: String,
    #[serde(default)]
    payload: Option<serde_json::Value>,
    /// Accepted for compatibility with older UIs and ignored: the server records the authenticated user.
    #[serde(default, rename = "requested_by")]
    _requested_by: Option<String>,
}

const MAX_BULK_COMMAND_CLIENT_IDS: usize = 10_000;

fn validate_bulk_command_client_ids(client_ids: &[String]) -> Result<(), (StatusCode, String)> {
    if client_ids.len() > MAX_BULK_COMMAND_CLIENT_IDS {
        return Err((
            StatusCode::BAD_REQUEST,
            "too many client ids".to_string(),
        ));
    }
    for client_id in client_ids {
        validate_client_identifier(client_id)?;
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct BulkCommandResult {
    queued: usize,
    results: Vec<serde_json::Value>,
}

async fn bulk_command_clients(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Json(payload): Json<BulkCommandRequest>,
) -> Result<AxumJson<BulkCommandResult>, (StatusCode, String)> {
    validate_bulk_command_client_ids(&payload.client_ids)?;
    let mut results = Vec::with_capacity(payload.client_ids.len());
    let mut queued = 0usize;
    for cid in &payload.client_ids {
        match queue_repository_command(
            &repository,
            cid,
            &payload.action,
            payload.payload.as_ref(),
            Some(&principal.username),
        )
        .await
        {
            Ok(rec) => {
                queued += 1;
                results.push(serde_json::json!({"client_id": cid, "ok": true, "action": rec.action, "requested_at": rec.requested_at}));
            }
            Err(error) => {
                let (_, safe_error) = command_queue_http_error(error);
                results.push(serde_json::json!({"client_id": cid, "ok": false, "error": safe_error}));
            }
        }
    }
    Ok(AxumJson(BulkCommandResult { queued, results }))
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct SceneDisplayAssignment {
    display_index: i64,
    layout_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct SceneRecord {
    id: String,
    name: String,
    description: Option<String>,
    created_at: String,
    updated_at: String,
    assignments: Vec<SceneDisplayAssignment>,
}

#[derive(Debug, Deserialize)]
struct SceneUpsertRequest {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    assignments: Vec<SceneDisplayAssignment>,
}

const MAX_SCENE_ASSIGNMENTS: usize = 64;

fn validate_scene_upsert(payload: &SceneUpsertRequest) -> Result<(), (StatusCode, String)> {
    if payload.name.trim().is_empty()
        || payload.name.len() > 256
        || payload
            .description
            .as_deref()
            .is_some_and(|description| description.len() > 4_096)
        || payload.assignments.len() > MAX_SCENE_ASSIGNMENTS
        || payload
            .assignments
            .iter()
            .any(|assignment| {
                !(0..=63).contains(&assignment.display_index)
                    || assignment
                        .layout_id
                        .as_deref()
                        .is_some_and(|layout_id| layout_id.len() > 256)
            })
    {
        return Err((StatusCode::BAD_REQUEST, "invalid scene assignments".to_string()));
    }
    Ok(())
}

fn validate_scene_id(id: &str) -> Result<(), (StatusCode, String)> {
    if id.trim().is_empty() || id.len() > 128 {
        return Err((StatusCode::BAD_REQUEST, "invalid scene identifier".to_string()));
    }
    Ok(())
}

async fn load_scene(repository: &ClientRepository, scene_id: &str) -> Result<Option<SceneRecord>, String> {
    let Some((id, name, description, created_at, updated_at, rows)) = repository.get_scene(scene_id).await? else {
        return Ok(None);
    };
    Ok(Some(SceneRecord {
        id,
        name,
        description,
        created_at,
        updated_at,
        assignments: rows
            .into_iter()
            .map(|(display_index, layout_id)| SceneDisplayAssignment { display_index, layout_id })
            .collect(),
    }))
}

const MAX_SCENE_LIST_ENTRIES: usize = 4096;

fn bounded_scene_ids(ids: Vec<String>) -> impl Iterator<Item = String> {
    ids.into_iter().take(MAX_SCENE_LIST_ENTRIES)
}

async fn list_scenes(
    State(repository): State<ClientRepository>,
) -> Result<AxumJson<Vec<SceneRecord>>, (StatusCode, String)> {
    let ids = repository
        .list_scene_ids()
        .await
        .map_err(|_| internal_server_error())?;
    let mut out = Vec::new();
    for id in bounded_scene_ids(ids) {
        if let Some(scene) = load_scene(&repository, &id)
            .await
            .map_err(|_| internal_server_error())?
        {
            out.push(scene);
        }
    }
    Ok(AxumJson(out))
}

async fn get_scene(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<AxumJson<SceneRecord>, (StatusCode, String)> {
    validate_scene_id(&id)?;
    load_scene(&repository, &id)
        .await
        .map_err(|_| internal_server_error())?
        .map(AxumJson)
        .ok_or((StatusCode::NOT_FOUND, "scene not found".to_string()))
}

async fn create_scene(
    State(repository): State<ClientRepository>,
    Json(payload): Json<SceneUpsertRequest>,
) -> Result<AxumJson<SceneRecord>, (StatusCode, String)> {
    validate_scene_upsert(&payload)?;
    let id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let assignments = payload
        .assignments
        .iter()
        .map(|a| (a.display_index, a.layout_id.clone()))
        .collect::<Vec<_>>();
    if !repository
        .save_scene(&id, &payload.name, payload.description.as_deref(), &now, &assignments, false)
        .await
        .map_err(|_| internal_server_error())?
    {
        return Err((StatusCode::INTERNAL_SERVER_ERROR, "scene insert failed".to_string()));
    }
    let scene = load_scene(&repository, &id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            "scene insert succeeded but scene could not be reloaded".to_string(),
        ))?;
    Ok(AxumJson(scene))
}

async fn update_scene(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    Json(payload): Json<SceneUpsertRequest>,
) -> Result<AxumJson<SceneRecord>, (StatusCode, String)> {
    validate_scene_id(&id)?;
    validate_scene_upsert(&payload)?;
    let now = Utc::now().to_rfc3339();
    let assignments = payload
        .assignments
        .iter()
        .map(|a| (a.display_index, a.layout_id.clone()))
        .collect::<Vec<_>>();
    let updated = repository
        .save_scene(&id, &payload.name, payload.description.as_deref(), &now, &assignments, true)
        .await
        .map_err(|_| internal_server_error())?;
    if !updated {
        return Err((StatusCode::NOT_FOUND, "scene not found".to_string()));
    }
    let scene = load_scene(&repository, &id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            "scene update succeeded but scene could not be reloaded".to_string(),
        ))?;
    Ok(AxumJson(scene))
}

async fn delete_scene(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_scene_id(&id)?;
    let deleted = repository
        .delete_scene(&id)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(serde_json::json!({"deleted": deleted, "id": id})))
}

async fn publish_scene_to_client(
    State(repository): State<ClientRepository>,
    Path((id, client_id)): Path<(String, String)>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_scene_id(&id)?;
    let scene = load_scene(&repository, &id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "scene not found".to_string()))?;
    let assignment_rows = scene
        .assignments
        .iter()
        .map(|a| (a.display_index, a.layout_id.clone()))
        .collect::<Vec<_>>();
    let updated = repository
        .publish_scene_assignments(&client_id, &assignment_rows)
        .await
        .map_err(|_| internal_server_error())?;
    crate::pg_notify::invalidate_client(&client_id).await;
    let indexes: Vec<i64> = scene.assignments.iter().map(|a| a.display_index).collect();
    let command_payload = serde_json::json!({
        "scene_id": id,
        "scene_name": scene.name,
        "all_displays": true,
        "display_indexes": indexes,
    });
    let queued = queue_repository_command(
        &repository,
        &client_id,
        "reload_layout",
        Some(&command_payload),
        Some("scene-publish"),
    )
    .await
    .map_err(|_| internal_server_error())?;
    Ok(AxumJson(serde_json::json!({
        "scene_id": id,
        "client_id": client_id,
        "updated": updated,
        "assignments": scene.assignments,
        "queued_command": queued,
    })))
}

#[derive(Debug, Serialize, Clone)]
pub(crate) struct ClientDisplayInfo {
    client_id: String,
    display_index: i64,
    connector: Option<String>,
    label: Option<String>,
    width: Option<i64>,
    height: Option<i64>,
    refresh_rate: Option<f32>,
    enabled: bool,
    assigned_layout_id: Option<String>,
    active_layout_id: Option<String>,
    pub(crate) last_seen: String,
    last_error: Option<String>,
    pub(crate) status: String,
    port: i64,
    orientation: String,
    control_method: String,
    display_key: Option<String>,
    gpu: Option<String>,
    gpu_driver: Option<String>,
    drm_device: Option<String>,
    blacklisted: bool,
    /// Present when the assigned layout is a set page
    #[serde(skip_serializing_if = "Option::is_none")]
    layout_set: Option<LayoutSetWithItems>,
    health: Option<String>,
    health_since: Option<String>,
    watchdog_last_recovery: Option<String>,
    watchdog_static: bool,
    watchdog_reason: Option<String>,
}

fn client_display_status(last_seen: &str) -> String {
    client_status_from_last_seen(last_seen)
}

/// Virtual clients are server-rendered preview targets. They do not emit a
/// physical-player heartbeat, so their creation timestamp must not make them
/// appear stale or offline. A virtual target is considered to observe the
/// current published revision because its config endpoint reads that immutable
/// revision directly from the server.
fn effective_client_display_status(is_virtual: bool, enabled: bool, last_seen: &str) -> String {
    if !enabled {
        "disconnected".to_string()
    } else if is_virtual {
        "online".to_string()
    } else {
        client_display_status(last_seen)
    }
}

fn effective_observed_revision(
    is_virtual: bool,
    target_revision: i64,
    observed_revision: Option<i64>,
) -> Option<i64> {
    if is_virtual && target_revision > 0 {
        Some(target_revision)
    } else {
        observed_revision
    }
}

async fn layout_propagation_status(
    State(repository): State<ClientRepository>,
    Path(layout_id): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    let _ = refresh_checkin_policy(&repository).await;
    let target_revision = repository
        .list_layout_revisions(&layout_id)
        .await
        .map_err(|_| internal_server_error())?
        .into_iter()
        .map(|revision| revision.revision)
        .max()
        .unwrap_or(0);
    let clients = load_registered_clients_from_rows(
        repository
            .list_registered_clients()
            .await
            .map_err(|_| internal_server_error())?,
    );
    let observations = nudge_registry().observed_layouts.lock().unwrap().clone();
    let mut targets = Vec::new();
    let mut acknowledged = 0usize;
    let mut pending = 0usize;
    let mut stale = 0usize;
    let mut offline = 0usize;

    for client in clients {
        let (_, client_layout_id, records) = repository
            .list_client_displays(&client.id)
            .await
            .map_err(|_| internal_server_error())?;
        let mut matched = false;
        for record in records {
            if record.assigned_layout_id.as_deref() != Some(layout_id.as_str()) {
                continue;
            }
            matched = true;
            let display_status = effective_client_display_status(
                client.is_virtual,
                record.enabled,
                &record.last_seen,
            );
            let observation = observations.get(&format!("{}:{}", client.id, record.display_index));
            let observed_revision = effective_observed_revision(
                client.is_virtual,
                target_revision,
                observation
                .filter(|observed| observed.layout_id == layout_id)
                .map(|observed| observed.revision),
            );
            let state = if display_status != "online" {
                offline += 1;
                display_status.clone()
            } else if observed_revision.unwrap_or(0) >= target_revision && target_revision > 0 {
                acknowledged += 1;
                "acknowledged".to_string()
            } else {
                pending += 1;
                "pending".to_string()
            };
            if observed_revision.is_some() && observed_revision.unwrap_or(0) < target_revision {
                stale += 1;
            }
            targets.push(serde_json::json!({
                "client_id": client.id,
                "client_name": client.name,
                "display_index": record.display_index,
                "connector": record.connector,
                "status": state,
                "connection_status": display_status,
                "assigned_layout_id": record.assigned_layout_id,
                "active_layout_id": record.active_layout_id,
                "target_revision": target_revision,
                "observed_revision": observed_revision,
                "observed_at": observation.map(|observed| observed.observed_at.clone()),
                "last_seen": record.last_seen,
            }));
        }
        if !matched && client_layout_id.as_deref() == Some(layout_id.as_str()) {
            let observation = observations.get(&client.id);
            let observed_revision = effective_observed_revision(
                client.is_virtual,
                target_revision,
                observation
                .filter(|observed| observed.layout_id == layout_id)
                .map(|observed| observed.revision),
            );
            let state = if client.status != "online" {
                offline += 1;
                client.status.clone()
            } else if observed_revision.unwrap_or(0) >= target_revision && target_revision > 0 {
                acknowledged += 1;
                "acknowledged".to_string()
            } else {
                pending += 1;
                "pending".to_string()
            };
            targets.push(serde_json::json!({
                "client_id": client.id,
                "client_name": client.name,
                "display_index": 0,
                "connector": null,
                "status": state,
                "connection_status": client.status,
                "assigned_layout_id": client_layout_id,
                "active_layout_id": client.active_layout_id,
                "target_revision": target_revision,
                "observed_revision": observed_revision,
                "observed_at": observation.map(|observed| observed.observed_at.clone()),
                "last_seen": client.last_seen,
            }));
        }
    }
    Ok(AxumJson(serde_json::json!({
        "layout_id": layout_id,
        "target_revision": target_revision,
        "target_count": targets.len(),
        "acknowledged_count": acknowledged,
        "pending_count": pending,
        "stale_count": stale,
        "offline_count": offline,
        "targets": targets,
    })))
}

pub(crate) async fn list_client_displays(
    State(repository): State<ClientRepository>,
    Extension(auth): Extension<crate::auth::AuthState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<AxumJson<Vec<ClientDisplayInfo>>, (StatusCode, String)> {
    require_client_or_admin_or_player(&repository, &auth, &id, None, &headers).await?;
    let _ = refresh_checkin_policy(&repository).await;
    let player_display_index = headers
        .get("X-SCREENTRA-PLAYER-CAPABILITY")
        .and_then(|value| value.to_str().ok())
        .and_then(|token| auth.player_capability_display_index(token, &id));
    let (is_virtual, _client_layout_id, records) = repository
        .list_client_displays(&id)
        .await
        .map_err(|_| internal_server_error())?;
    let blacklisted_keys = repository
        .list_client_display_blacklist(&id)
        .await
        .map_err(|_| internal_server_error())?;
    let mut out = Vec::<ClientDisplayInfo>::new();
    for record in records {
        let display_index = record.display_index;
        if player_display_index.is_some_and(|allowed| allowed != display_index as i64) {
            continue;
        }
        let display_key = record.display_key.clone();
        let blacklisted = display_key
            .as_ref()
            .is_some_and(|key| blacklisted_keys.iter().any(|item| item == key));
        let enabled = record.enabled;
        let last_seen = record.last_seen.clone();
        let assigned_layout_id = match resolve_player_content(&repository, &id, Some(display_index as i64), true).await {
            Ok(resolved) => resolved.layout_id,
            Err(_) => record.assigned_layout_id.clone(),
        };
        out.push(ClientDisplayInfo {
            client_id: record.client_id,
            display_index,
            connector: record.connector,
            label: record.label,
            width: record.width,
            height: record.height,
            refresh_rate: record.refresh_rate,
            enabled,
            assigned_layout_id,
            active_layout_id: record.active_layout_id,
            last_seen: last_seen.clone(),
            last_error: record.last_error,
            status: effective_client_display_status(is_virtual, enabled, &last_seen),
            port: 3900 + display_index,
            orientation: record.orientation,
            control_method: record.control_method,
            display_key,
            gpu: record.gpu,
            gpu_driver: record.gpu_driver,
            drm_device: record.drm_device,
            blacklisted,
            layout_set: None,
            health: record.health,
            health_since: record.health_since,
            watchdog_last_recovery: record.watchdog_last_recovery,
            watchdog_static: record.watchdog_static,
            watchdog_reason: record.watchdog_reason,
        });
    }

    // Attach layout sets for set-page layouts
    if !out.is_empty() {
        let layout_ids: Vec<String> = out.iter()
            .filter_map(|d| d.assigned_layout_id.clone())
            .collect();
        if !layout_ids.is_empty() {
            let sets_map = repository.get_layout_sets_for_layouts(&layout_ids)
            .await
            .map_err(|_| internal_server_error())?;
            let now = Utc::now();
            let mut layout_windows = std::collections::HashMap::<String, Layout>::new();
            for set in sets_map.values() {
                for entry in &set.items {
                    if !layout_windows.contains_key(&entry.layout_id) {
                        if let Ok(Some(layout)) = repository.get_layout(&entry.layout_id).await {
                            layout_windows.insert(entry.layout_id.clone(), layout);
                        }
                    }
                }
            }
            for disp in out.iter_mut() {
                if let Some(ref lid) = disp.assigned_layout_id {
                    disp.layout_set = sets_map.get(lid).map(|set| {
                        crate::content_expiry::filter_active_set_entries(
                            set,
                            |layout_id| {
                                layout_windows.get(layout_id).is_some_and(|layout| {
                                    crate::content_expiry::layout_is_active(layout, now)
                                })
                            },
                            now,
                        )
                    }).filter(|set| !set.items.is_empty());
                }
            }
        }
    }

    Ok(AxumJson(out))
}

#[derive(Debug, Deserialize)]
struct BulkAssignDisplaysRequest {
    layout_id: Option<String>,
}

pub(crate) fn validate_client_display_index(index: i64) -> Result<(), (StatusCode, String)> {
    if !(0..=63).contains(&index) {
        return Err((StatusCode::BAD_REQUEST, "invalid display index".to_string()));
    }
    Ok(())
}

fn validate_optional_layout_id(layout_id: Option<&str>) -> Result<(), (StatusCode, String)> {
    if layout_id.is_some_and(|value| {
        value.len() > 256 || value.chars().any(|character| character.is_control())
    }) {
        return Err((StatusCode::BAD_REQUEST, "invalid layout id".to_string()));
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct BulkAssignDisplaysResult {
    updated: usize,
    client_id: String,
}

async fn bulk_assign_displays(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    Json(payload): Json<BulkAssignDisplaysRequest>,
) -> Result<AxumJson<BulkAssignDisplaysResult>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    validate_optional_layout_id(payload.layout_id.as_deref())?;
    reject_label_layout_id(&repository, payload.layout_id.as_deref()).await?;
    let updated = repository
        .bulk_set_display_layout(&id, payload.layout_id.as_deref())
        .await
        .map_err(|_| internal_server_error())?;
    crate::pg_notify::invalidate_client(&id).await;
    Ok(AxumJson(BulkAssignDisplaysResult {
        updated,
        client_id: id,
    }))
}

async fn get_client_display_config(
    State(repository): State<ClientRepository>,
    Extension(auth): Extension<crate::auth::AuthState>,
    headers: HeaderMap,
    Path((id, index)): Path<(String, i64)>,
) -> Result<Response, (StatusCode, String)> {
    validate_client_display_index(index)?;
    require_client_or_admin_or_player(&repository, &auth, &id, Some(index), &headers).await?;
    let cache_key = crate::response_cache::CacheKey::DisplayConfig {
        client_id: id.clone(),
        display_index: index,
    };
    if let Some(entry) = crate::response_cache::lookup(&cache_key) {
        return cached_config_http_response(&headers, &entry, &crate::checkin::cached_policy());
    }
    let (_assigned_layout_id, orientation) = repository
        .get_display_config(&id, index)
        .await
        .map_err(|_| internal_server_error())?;
    let resolved = resolve_player_content(&repository, &id, Some(index), true)
        .await
        .map_err(|_| internal_server_error())?;
    let layout_id = resolved.layout_id.clone();
    let published_revision = if let Some(ref lid) = layout_id {
        repository
            .list_layout_revisions(lid)
            .await
            .map_err(|_| internal_server_error())?
            .into_iter()
            .map(|r| r.revision)
            .max()
    } else {
        None
    };
    let policy = refresh_checkin_policy(&repository).await;
    let mut payload = serde_json::json!({
        "client_id": id,
        "display_index": index,
        "assigned_layout_id": layout_id,
        "active_layout_revision": published_revision,
        "layout": serde_json::Value::Null,
        "port": 3900 + index,
        "server_time": Utc::now().to_rfc3339(),
        "sync_interval_seconds": 30,
        "next_checkin_seconds": policy.next_checkin_seconds(),
        "orientation": orientation,
    });
    insert_next_change_at(&mut payload, resolved.next_change_at.clone());
    insert_watchdog_config_hints(&repository, &id, index, &resolved, true, &mut payload)
        .await
        .map_err(|_| internal_server_error())?;
    if let Err(error) =
        crate::prefetch::insert_prefetch_fields(&repository, &id, index, &mut payload).await
    {
        log::warn!("prefetch manifest for client {id} display {index} failed: {error}");
    }
    if let Err(error) =
        crate::emergency::insert_emergency_field(&repository, &id, Some(index), &mut payload).await
    {
        log::warn!("emergency payload for client {id} display {index} failed: {error}");
        if let Some(object) = payload.as_object_mut() {
            object.insert("emergency".to_string(), serde_json::Value::Null);
        }
    }
    let layout = resolved
        .layout
        .map(serde_json::to_value)
        .transpose()
        .map_err(|_| internal_server_error())?;
    if let Some(object) = payload.as_object_mut() {
        object.insert("layout".to_string(), layout.unwrap_or(serde_json::Value::Null));
        if let Some(layout_set) = resolved.layout_set {
            object.insert(
                "layout_set".to_string(),
                serde_json::to_value(layout_set).map_err(|_| internal_server_error())?,
            );
        }
    }
    let canonical = crate::response_cache::canonical_config_bytes(&payload)
        .map_err(|_| internal_server_error())?;
    let entry = crate::response_cache::store_canonical(
        cache_key,
        canonical,
        Some(id.clone()),
        layout_id.clone(),
        None,
    );
    cached_config_http_response(&headers, &entry, &policy)
}

#[derive(Debug, Deserialize)]
struct DisplayCommandRequest {
    action: String,
    #[serde(default)]
    payload: Option<serde_json::Value>,
    #[serde(default)]
    requested_by: Option<String>,
}

async fn set_client_display_command(
    State(repository): State<ClientRepository>,
    Path((id, index)): Path<(String, i64)>,
    Json(payload): Json<DisplayCommandRequest>,
) -> Result<AxumJson<CommandRecord>, (StatusCode, String)> {
    validate_client_display_index(index)?;
    let mut command_payload = payload
        .payload
        .clone()
        .unwrap_or_else(|| serde_json::json!({}));
    if !command_payload.is_object() {
        command_payload = serde_json::json!({ "value": command_payload });
    }
    if let Some(obj) = command_payload.as_object_mut() {
        obj.insert(
            "display_index".to_string(),
            serde_json::Value::Number(serde_json::Number::from(index)),
        );
        // Add has_layout: true if this display has a layout assigned OR
        // was seen recently (within 3 heartbeat cycles / ~90s). Displays
        // that were seen before but have gone offline (last_seen stale) will
        // not trigger a retry — avoids hammering a display that is gone.
        if payload.action == "ddc_set" {
            let has_layout = {
                let row = repository
                    .get_display_assignment_and_last_seen(&id, index)
                    .await
                    .map_err(|_| internal_server_error())?;
                match row {
                    Some((Some(_), _)) => true,
                    Some((None, last_seen)) => {
                        if let Ok(last_dt) = chrono::DateTime::parse_from_rfc3339(&last_seen) {
                            let age_secs = Utc::now()
                                .signed_duration_since(last_dt.with_timezone(&Utc))
                                .num_seconds();
                            age_secs <= crate::checkin::online_threshold_secs()
                        } else {
                            false
                        }
                    }
                    None => false,
                }
            };
            obj.insert("has_layout".to_string(), serde_json::Value::Bool(has_layout));
        }
    }
    let rec = queue_repository_command(
        &repository,
        &id,
        &payload.action,
        Some(&command_payload),
        payload.requested_by.as_deref(),
    )
    .await
    .map_err(command_queue_http_error)?;
    Ok(AxumJson(rec))
}

#[derive(Debug, Deserialize)]
struct DisplayLayoutRequest {
    layout_id: Option<String>,
}

async fn set_client_display_layout(
    State(repository): State<ClientRepository>,
    Path((id, index)): Path<(String, i64)>,
    Json(payload): Json<DisplayLayoutRequest>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_display_index(index)?;
    validate_optional_layout_id(payload.layout_id.as_deref())?;
    reject_label_layout_id(&repository, payload.layout_id.as_deref()).await?;
    let updated = repository
        .set_display_layout(&id, index, payload.layout_id.as_deref())
        .await
        .map_err(|_| internal_server_error())?;
    crate::pg_notify::invalidate_client(&id).await;
    let command_payload = serde_json::json!({
        "display_index": index,
        "assigned_layout_id": payload.layout_id,
    });
    let queued = queue_repository_command(
        &repository,
        &id,
        "reload_layout",
        Some(&command_payload),
        Some("web-ui"),
    )
    .await
    .map_err(command_queue_http_error)?;
    Ok(AxumJson(serde_json::json!({
        "updated": updated,
        "client_id": id,
        "display_index": index,
        "assigned_layout_id": payload.layout_id,
        "queued_command": queued,
    })))
}

#[derive(Debug, Deserialize)]
struct DisplayOrientationRequest {
    orientation: String,
}

#[derive(Debug, Deserialize)]
struct DisplayControlMethodRequest {
    control_method: String,
}

async fn get_client_display_control(
    State(repository): State<ClientRepository>,
    Path((id, index)): Path<(String, i64)>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_display_index(index)?;
    let row = repository
        .get_display_control(&id, index)
        .await
        .map_err(|_| internal_server_error())?;
    let Some(row) = row else {
        return Err((StatusCode::NOT_FOUND, "Display not found".to_string()));
    };

    Ok(AxumJson(serde_json::json!({
        "client_id": id,
        "display_index": index,
        "connector": row.0,
        "label": row.1,
        "width": row.2,
        "height": row.3,
        "refresh_rate": row.4,
        "enabled": row.5,
        "orientation": row.6,
        "control_method": row.7,
    })))
}

async fn set_client_display_control_method(
    State(repository): State<ClientRepository>,
    Path((id, index)): Path<(String, i64)>,
    Json(payload): Json<DisplayControlMethodRequest>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_display_index(index)?;
    let method = match payload.control_method.as_str() {
        "ddc" | "cec" | "ir" | "dpms" | "auto" => payload.control_method.clone(),
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("Invalid control_method '{}'. Valid: ddc, cec, ir, dpms, auto", other),
            ));
        }
    };
    let updated = repository
        .set_display_control_method(&id, index, &method)
        .await
        .map_err(|_| internal_server_error())?;
    if updated == 0 {
        return Err((StatusCode::NOT_FOUND, "Display not found".to_string()));
    }
    Ok(AxumJson(serde_json::json!({
        "updated": updated,
        "client_id": id,
        "display_index": index,
        "control_method": method,
    })))
}

async fn persist_register_update_result(
    repository: &ClientRepository,
    client_id: &str,
    result: Option<&serde_json::Value>,
    now: &str,
) {
    let Some(result) = result else {
        return;
    };
    if let Err(error) =
        crate::client_updates::ingest_client_update_result(repository, client_id, result, now).await
    {
        log::warn!("failed to persist client update result for {client_id}: {error}");
    }
}

async fn persist_register_prefetch(
    repository: &ClientRepository,
    client_id: &str,
    prefetch: Option<&serde_json::Value>,
    now: &str,
) {
    let Some(prefetch) = prefetch else {
        return;
    };
    if let Err(error) =
        crate::prefetch::ingest_client_status(repository, client_id, prefetch, now).await
    {
        log::warn!("failed to persist client prefetch status for {client_id}: {error}");
    }
}

async fn persist_register_emergency(
    repository: &ClientRepository,
    client_id: &str,
    emergency: Option<bool>,
) {
    let Some(capable) = emergency else {
        return;
    };
    if let Err(error) =
        crate::emergency::persist_emergency_capable(repository, client_id, capable).await
    {
        log::warn!("failed to persist emergency capability for {client_id}: {error}");
    }
}

async fn persist_register_watchdog(
    repository: &ClientRepository,
    client_id: &str,
    watchdog: Option<&serde_json::Value>,
) {
    let samples = crate::display_watchdog::parse_watchdog_report(watchdog);
    if samples.is_empty() {
        return;
    }
    if let Err(error) = repository
        .persist_display_watchdog_health(client_id, &samples)
        .await
    {
        log::warn!("failed to persist display watchdog health for {client_id}: {error}");
    }
}

#[derive(Debug, Deserialize)]
struct DisplayWatchdogStaticRequest {
    watchdog_static: bool,
}

async fn set_client_display_watchdog_static(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<crate::middleware::AuthenticatedPrincipal>,
    Path((id, index)): Path<(String, i64)>,
    Json(payload): Json<DisplayWatchdogStaticRequest>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    validate_client_display_index(index)?;
    let updated = repository
        .set_display_watchdog_static(&id, index, payload.watchdog_static)
        .await
        .map_err(|_| internal_server_error())?;
    if updated == 0 {
        return Err((StatusCode::NOT_FOUND, "Display not found".to_string()));
    }
    let now = Utc::now().to_rfc3339();
    let detail = format!("display={index} watchdog_static={}", payload.watchdog_static);
    let _ = repository
        .record_audit_event(
            Some(&principal.username),
            Some(&principal.role),
            "client_display_watchdog_static",
            Some(&id),
            "success",
            Some(&detail),
            &now,
        )
        .await;
    crate::pg_notify::invalidate_client(&id).await;
    let state = repository
        .get_display_watchdog_state(&id, index)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "Display not found".to_string()))?;
    Ok(AxumJson(serde_json::json!({
        "updated": updated,
        "client_id": id,
        "display_index": index,
        "health": state.0,
        "health_since": state.1,
        "watchdog_last_recovery": state.2,
        "watchdog_static": state.3,
        "watchdog_reason": state.4,
    })))
}

async fn set_client_display_orientation(
    State(repository): State<ClientRepository>,
    Path((id, index)): Path<(String, i64)>,
    Json(payload): Json<DisplayOrientationRequest>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_display_index(index)?;
    let orientation = match payload.orientation.as_str() {
        "normal" | "flipped" | "rotated_left" | "rotated_right" => payload.orientation.clone(),
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                format!(
                    "Invalid orientation '{}'. Valid values: normal, flipped, rotated_left, rotated_right",
                    other
                ),
            ))
        }
    };
    let updated = repository
        .set_display_orientation(&id, index, &orientation)
        .await
        .map_err(|_| internal_server_error())?;
    if updated == 0 {
        return Err((StatusCode::NOT_FOUND, "Display not found".to_string()));
    }
    crate::pg_notify::invalidate_client(&id).await;
    let command_payload = serde_json::json!({
        "display_index": index,
        "orientation": orientation,
    });
    let queued = queue_repository_command(&repository, &id, "reload_layout", Some(&command_payload), Some("web-ui"))
        .await
        .map_err(command_queue_http_error)?;
    Ok(AxumJson(serde_json::json!({
        "updated": updated,
        "client_id": id,
        "display_index": index,
        "orientation": orientation,
        "queued_command": queued,
    })))
}

async fn clear_client_display_command(
    State(repository): State<ClientRepository>,
    Path((id, index)): Path<(String, i64)>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_display_index(index)?;
    // Real clearing: delete only when the queued command targets this display_index,
    // otherwise fall back to deleting the client-wide command so callers can be sure
    // a stale command is not blocking their next queued action.
    let deleted = repository
        .clear_client_display_command(&id, index)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(serde_json::json!({
        "cleared": deleted,
        "client_id": id,
        "display_index": index,
    })))
}

async fn delete_client_history(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    let rows = repository
        .delete_client_history(&id)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(
        serde_json::json!({"deleted": rows, "client_id": id}),
    ))
}

async fn get_client_history(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<ClientHistoryQuery>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 1000);
    let mut records = repository
        .list_client_heartbeats(&id, limit as i64)
        .await
        .map_err(|_| internal_server_error())?
        .into_iter()
        .map(|(recorded_at, cpu_usage, cpu_temp, memory_used, memory_total, disk_used, disk_total, uptime_seconds)| {
            HeartbeatRecord {
                recorded_at,
                cpu_usage,
                cpu_temp,
                memory_used,
                memory_total,
                disk_used,
                disk_total,
                uptime_seconds,
            }
        })
        .collect::<Vec<_>>();
    records.reverse();
    Ok(AxumJson(
        serde_json::json!({"client_id": id, "count": records.len(), "heartbeats": records}),
    ))
}

async fn delete_virtual_client(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<AxumJson<DeleteClientResponse>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    let deleted = repository
        .delete_virtual_client(&id)
        .await
        .map_err(|_| internal_server_error())?;
    if !deleted {
        return Err((StatusCode::NOT_FOUND, "Not a virtual client".to_string()));
    }
    nudge_registry().last_nudge.lock().unwrap().remove(&id);
    nudge_registry().observed_layouts.lock().unwrap().retain(|key, _| key != &id && !key.starts_with(&format!("{}:", id)));
    Ok(AxumJson(DeleteClientResponse { deleted, client_id: id }))
}

async fn delete_client(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<AxumJson<DeleteClientResponse>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    let deleted = repository
        .delete_client(&id)
        .await
        .map_err(|_| internal_server_error())?;
    nudge_registry().last_nudge.lock().unwrap().remove(&id);
    nudge_registry().observed_layouts.lock().unwrap().retain(|key, _| key != &id && !key.starts_with(&format!("{}:", id)));
    crate::pg_notify::invalidate_client(&id).await;
    Ok(AxumJson(DeleteClientResponse {
        deleted,
        client_id: id,
    }))
}

async fn nudge_client(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<AxumJson<NudgeResponse>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    let layout_id = repository
        .get_client_assignment(&id)
        .await
        .map_err(|_| internal_server_error())?;
    let now = Utc::now().to_rfc3339();
    nudge_registry()
        .last_nudge
        .lock()
        .unwrap()
        .insert(id.clone(), (now.clone(), layout_id.clone()));
    Ok(AxumJson(NudgeResponse {
        client_id: id,
        requested_at: now,
        layout_id,
    }))
}

#[derive(Debug, Serialize)]
struct LayoutRender {
    id: String,
    name: String,
    widgets: Vec<serde_json::Value>,
    background: String,
    width: u32,
    height: u32,
    canvas_orientation: String,
}

fn calendar_source_url(layout: &Layout, widget_id: &str) -> Option<String> {
    let widget = layout
        .widgets
        .iter()
        .find(|widget| widget.id == widget_id && widget.widget_type == WidgetType::Calendar)?;
    ["ics_url", "ical_url", "ical", "calendar_url"]
        .into_iter()
        .find_map(|key| {
            widget
                .props
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned)
        })
}

fn redact_calendar_sources(layout: &mut Layout) {
    for widget in &mut layout.widgets {
        if widget.widget_type != WidgetType::Calendar {
            continue;
        }
        let configured = ["ics_url", "ical_url", "ical", "calendar_url"]
            .into_iter()
            .any(|key| {
                widget
                    .props
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|value| !value.trim().is_empty())
            });
        let Some(props) = widget.props.as_object_mut() else {
            continue;
        };
        for key in ["ics_url", "ical_url", "ical", "calendar_url"] {
            props.remove(key);
        }
        if configured {
            props.insert(
                "_calendar_source_configured".to_string(),
                serde_json::Value::Bool(true),
            );
        } else {
            props.remove("_calendar_source_configured");
        }
    }
}

/// Preserve calendar feed sources when a public/redacted layout is sent back
/// through the editor. The public layout removes the source URL and leaves a
/// marker; an explicit editor clear still sends an empty source property and
/// is therefore honored.
fn preserve_calendar_sources(existing: &Layout, incoming: &mut Layout) {
    for old_widget in &existing.widgets {
        if old_widget.widget_type != WidgetType::Calendar {
            continue;
        }
        let Some((source_key, source_url)) = ["ics_url", "ical_url", "ical", "calendar_url"]
            .into_iter()
            .find_map(|key| {
                old_widget
                    .props
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|url| !url.is_empty())
                    .map(|url| (key, url.to_string()))
            })
        else {
            continue;
        };
        let Some(new_widget) = incoming.widgets.iter_mut().find(|widget| widget.id == old_widget.id) else {
            continue;
        };
        if new_widget.widget_type != WidgetType::Calendar {
            continue;
        }
        let Some(props) = new_widget.props.as_object_mut() else {
            continue;
        };
        let has_source_property = ["ics_url", "ical_url", "ical", "calendar_url"]
            .into_iter()
            .any(|key| props.contains_key(key));
        let has_source_value = ["ics_url", "ical_url", "ical", "calendar_url"]
            .into_iter()
            .any(|key| {
                props
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|url| !url.trim().is_empty())
            });
        if !has_source_property && !has_source_value {
            props.insert(source_key.to_string(), serde_json::Value::String(source_url));
        }
    }
}

async fn get_player_layout(
    State(repository): State<ClientRepository>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, (StatusCode, String)> {
    validate_optional_layout_id(Some(&id))?;
    let cache_key = crate::response_cache::CacheKey::LayoutPlayer {
        layout_id: id.clone(),
    };
    if let Some(entry) = crate::response_cache::lookup(&cache_key) {
        return Ok(crate::response_cache::conditional_json_response(
            &headers,
            entry.canonical_bytes,
            &entry.etag,
        ));
    }
    let mut layout = repository
        .get_layout(&id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "Layout not found".to_string()))?;
    if layout.kind == "label" {
        return Err((StatusCode::NOT_FOUND, "Layout not found".to_string()));
    }
    if !crate::content_expiry::layout_is_active(&layout, Utc::now()) {
        return Err((StatusCode::NOT_FOUND, "Layout not found".to_string()));
    }
    redact_calendar_sources(&mut layout);
    crate::camera_rtsp::redact_public(&mut layout);
    // Players render the layout row; the data-capture pin (table, schema
    // version, fields) comes from the latest published revision so every
    // submit names the revision it was collected under.
    layout.data_capture = None;
    // Data-table display is authorized by the published layout, not the draft.
    layout.widgets.retain(|widget| widget.widget_type != WidgetType::DataTableDisplay);
    match crate::interactive_data::revision_snapshot(&repository, &id, None).await {
        Ok(Some((revision, snapshot))) => {
            layout.widgets.extend(crate::interactive_data::display::player_widgets(&snapshot));
            if let Some(mut capture) = snapshot.get("data_capture").cloned().filter(|c| c.is_object()) {
                capture["layout_revision"] = serde_json::json!(revision);
                layout.data_capture = Some(capture);
            }
        }
        Ok(None) => {}
        Err(error) => log::warn!("could not read published data pin for layout {id}: {error}"),
    }
    let bytes = serde_json::to_vec(&crate::show_on_trigger::inject_player_layout(&layout)).map_err(|_| internal_server_error())?;
    let entry = crate::response_cache::store_canonical(
        cache_key,
        bytes,
        None,
        Some(id),
        None,
    );
    Ok(crate::response_cache::conditional_json_response(
        &headers,
        entry.canonical_bytes,
        &entry.etag,
    ))
}

/// Phase 6 (0.1.12): converts legacy camera widgets once, before the server listens.  Public layout reads no longer
/// redact `stream_url`, so a failure here stops the start instead of serving layouts that may still hold one.
pub(crate) async fn migrate_legacy_layouts(repository: &ClientRepository) {
    if let Err(error) = addon_camera::migrate_legacy_camera_widgets(repository).await {
        eprintln!("FATAL: legacy camera widget migration failed: {error}");
        std::process::exit(1);
    }
    match migrate_layout_representation(repository).await {
        Ok(0) => {}
        Ok(n) => log::info!("layout normalization: {n} layout(s) converted to percent geometry / canonical text and clock props"),
        Err(error) => log::warn!("layout normalization skipped: {error}"),
    }
}

/// 0.1.13: rewrites stored layouts with mixed fraction/percent geometry, `props.text` text widgets or `12h`/`24h`
/// clocks into the one representation (see `layout_normalize`).  Idempotent; returns how many layouts changed.
pub(crate) async fn migrate_layout_representation(repository: &ClientRepository) -> Result<usize, String> {
    let mut changed = 0;
    for mut layout in repository.list_layouts().await? {
        if crate::layout_normalize::normalize_layout(&mut layout) {
            repository.save_layout(&layout).await?;
            changed += 1;
        }
    }
    Ok(changed)
}

/// Phase 6 (0.1.12): routes removed together with the weather/traffic/camera compatibility shims.  `410 Gone`
/// names the add-on route that replaced each one (old players and bookmarks get a clear answer, not the SPA).
async fn legacy_route_gone(uri: axum::http::Uri) -> (StatusCode, AxumJson<serde_json::Value>) {
    let path = uri.path().to_string();
    let replacement = legacy_route_replacement(&path);
    (
        StatusCode::GONE,
        AxumJson(serde_json::json!({
            "error": "gone",
            "message": format!("{path} was removed in 0.1.12; use {replacement}"),
            "replacement": replacement,
        })),
    )
}

fn legacy_route_replacement(path: &str) -> &'static str {
    match path {
        "/api/weather/forecast" => "/api/addons/screentra.weather/public/forecast",
        "/api/weather/lookup" => "/api/addons/screentra.weather/public/lookup",
        "/api/traffic/events" => "/api/addons/screentra.traffic/public/events",
        "/api/traffic/map.png" => "/api/addons/screentra.traffic/public/map/image",
        _ => "the screentra.camera add-on (/api/addons/screentra.camera/media/{camera})",
    }
}

/// Phase 6: camera URLs and credentials are no longer stored in layouts.  A camera widget that still carries a
/// `stream_url` (an old editor or API client) is refused instead of silently storing a plaintext credential.
fn reject_legacy_camera_urls(layout: &Layout) -> Result<(), (StatusCode, String)> {
    let legacy = layout.widgets.iter().any(|w| {
        w.widget_type == WidgetType::Camera
            && w.props.get("stream_url").and_then(serde_json::Value::as_str).is_some_and(|u| !u.trim().is_empty())
    });
    if legacy {
        return Err((
            StatusCode::BAD_REQUEST,
            "Camera widgets no longer take a stream_url: add the camera in the Camera add-on (screentra.camera) and select it".to_string(),
        ));
    }
    Ok(())
}

async fn render_layout(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<AxumJson<LayoutRender>, (StatusCode, String)> {
    validate_optional_layout_id(Some(&id))?;
    let layout = repository
        .get_layout(&id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, format!("Layout {} not found", id)))?;
    let mut public_layout = layout;
    redact_calendar_sources(&mut public_layout);
    crate::camera_rtsp::redact_public(&mut public_layout);
    let widgets_json = serde_json::to_value(&public_layout.widgets)
        .map_err(|_| internal_server_error())?;
    let widgets_arr = widgets_json.as_array().cloned().unwrap_or_default();
    Ok(AxumJson(LayoutRender {
        id: public_layout.id,
        name: public_layout.name,
        widgets: widgets_arr,
        background: String::new(),
        width: if public_layout.canvas_orientation == "portrait" { 1080 } else { 1920 },
        height: if public_layout.canvas_orientation == "portrait" { 1920 } else { 1080 },
        canvas_orientation: public_layout.canvas_orientation,
    }))
}

fn command_result_metadata(value: &serde_json::Value) -> (String, bool) {
    let action = value
        .get("action")
        .and_then(serde_json::Value::as_str)
        .filter(|action| !action.is_empty())
        .unwrap_or("unknown")
        .to_string();
    let ok = value
        .get("ok")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    (action, ok)
}

fn sanitized_command_result(value: &serde_json::Value) -> serde_json::Value {
    let mut result = serde_json::Map::new();
    for key in ["action", "display_index", "ok", "started_at", "finished_at", "requested_at", "command_id"] {
        if let Some(field) = value.get(key) {
            match field {
                serde_json::Value::String(text) => {
                    let bounded = text.chars().take(256).collect::<String>();
                    result.insert(key.to_string(), serde_json::Value::String(bounded));
                }
                serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
                    result.insert(key.to_string(), field.clone());
                }
                _ => {}
            }
        }
    }
    if let Some(message) = value.get("message").and_then(serde_json::Value::as_str) {
        result.insert(
            "message".to_string(),
            serde_json::Value::String(message.chars().take(256).collect()),
        );
    }
    for key in ["bundle_id", "sha256"] {
        if let Some(text) = value.get(key).and_then(serde_json::Value::as_str) {
            result.insert(
                key.to_string(),
                serde_json::Value::String(text.chars().take(128).collect()),
            );
        }
    }
    for key in ["size_bytes", "redaction_count", "files_removed", "bytes_removed"] {
        if let Some(number) = value.get(key).and_then(serde_json::Value::as_u64) {
            result.insert(key.to_string(), serde_json::Value::Number(number.into()));
        } else if let Some(number) = value.get(key).and_then(serde_json::Value::as_i64) {
            result.insert(key.to_string(), serde_json::json!(number));
        }
    }
    if let Some(sources) = value.get("included_sources").and_then(serde_json::Value::as_array) {
        let bounded = sources
            .iter()
            .filter_map(serde_json::Value::as_str)
            .take(32)
            .map(|item| serde_json::Value::String(item.chars().take(64).collect()))
            .collect::<Vec<_>>();
        result.insert("included_sources".to_string(), serde_json::Value::Array(bounded));
    }
    if let Some(warnings) = value.get("warnings").and_then(serde_json::Value::as_array) {
        let bounded = warnings
            .iter()
            .filter_map(serde_json::Value::as_str)
            .take(16)
            .map(|item| serde_json::Value::String(item.chars().take(128).collect()))
            .collect::<Vec<_>>();
        result.insert("warnings".to_string(), serde_json::Value::Array(bounded));
    }
    serde_json::Value::Object(result)
}

const MAX_CLIENT_REGISTRATION_DISPLAYS: usize = 64;

fn validate_client_registration_display_count(count: usize) -> Result<(), (StatusCode, String)> {
    if count > MAX_CLIENT_REGISTRATION_DISPLAYS {
        return Err((
            StatusCode::BAD_REQUEST,
            "too many client displays".to_string(),
        ));
    }
    Ok(())
}

fn validate_client_registration_text(
    value: Option<&str>,
    max_bytes: usize,
    field: &str,
) -> Result<(), (StatusCode, String)> {
    if value.is_some_and(|text| text.len() > max_bytes || text.chars().any(|character| character.is_control())) {
        return Err((StatusCode::BAD_REQUEST, format!("invalid {field}")));
    }
    Ok(())
}

fn validate_client_registration_payload(
    payload: &ClientRegisterRequest,
) -> Result<(), (StatusCode, String)> {
    if let Some(client_id) = payload.client_id.as_deref() {
        validate_client_identifier(client_id)?;
    }
    validate_client_registration_text(payload.hostname.as_deref(), 256, "hostname")?;
    validate_client_registration_text(payload.address.as_deref(), 256, "address")?;
    validate_client_registration_text(payload.role.as_deref(), 64, "role")?;
    validate_client_registration_text(payload.version.as_deref(), 128, "version")?;
    validate_client_registration_text(payload.identity_source.as_deref(), 64, "identity source")?;
    validate_client_registration_text(payload.last_command_at.as_deref(), 64, "command timestamp")?;
    validate_optional_layout_id(payload.active_layout_id.as_deref())?;
    if let Some(theme) = payload.theme.as_deref() {
        validate_client_theme(theme)?;
    }
    if let Some(binding) = payload.touch_binding.as_ref() {
        let size = serde_json::to_vec(binding)
            .map_err(|_| (StatusCode::BAD_REQUEST, "invalid touch binding".to_string()))?
            .len();
        if size > 64 * 1024 {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "touch binding is too large".to_string()));
        }
    }
    for display in &payload.displays {
        if !(0..=63).contains(&display.display_index)
            || display.width.is_some_and(|width| width == 0 || width > 16_384)
            || display.height.is_some_and(|height| height == 0 || height > 16_384)
        {
            return Err((StatusCode::BAD_REQUEST, "invalid display report".to_string()));
        }
        validate_client_registration_text(display.connector.as_deref(), 256, "display connector")?;
        validate_client_registration_text(display.label.as_deref(), 256, "display label")?;
        validate_client_registration_text(display.last_error.as_deref(), 512, "display error")?;
    }
    Ok(())
}

/// Normalize a candidate player-facing server URL to `scheme://host[:port]`.
/// HTTPS is required except for loopback HTTP, matching the player client's
/// `validate_server_url` check.
pub(crate) fn normalize_advertised_server_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return None;
    }
    if parsed.path() != "/" && !parsed.path().is_empty() {
        return None;
    }
    let host = parsed.host_str()?;
    if host.is_empty() {
        return None;
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        return None;
    }
    let scheme = parsed.scheme();
    let loopback = matches!(host, "127.0.0.1" | "localhost" | "::1");
    if scheme == "http" {
        if !loopback {
            return None;
        }
    } else if scheme != "https" {
        return None;
    }
    let host_for_origin = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let mut origin = format!("{scheme}://{host_for_origin}");
    if let Some(port) = parsed.port() {
        origin.push(':');
        origin.push_str(&port.to_string());
    }
    Some(origin)
}

fn request_origin_scheme(headers: &HeaderMap, uri: &Uri) -> &'static str {
    if let Some(scheme) = uri.scheme_str() {
        if scheme.eq_ignore_ascii_case("https") {
            return "https";
        }
        if scheme.eq_ignore_ascii_case("http") {
            return "http";
        }
    }
    if let Some(proto) = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(',').next().unwrap_or(value).trim())
    {
        if proto.eq_ignore_ascii_case("https") {
            return "https";
        }
        if proto.eq_ignore_ascii_case("http") {
            return "http";
        }
    }
    if std::env::var("SIGNAGE_TLS").as_deref() == Ok("0") {
        "http"
    } else {
        "https"
    }
}

fn request_origin_server_url(headers: &HeaderMap, uri: &Uri) -> Option<String> {
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    if host.contains('/') || host.contains('@') || host.contains(' ') {
        return None;
    }
    let scheme = request_origin_scheme(headers, uri);
    normalize_advertised_server_url(&format!("{scheme}://{host}"))
}

/// Standalone check-in advertisement: `SIGNAGE_PUBLIC_URL` when valid, otherwise
/// the request origin. Returns `None` when neither source yields a usable URL.
pub(crate) fn standalone_checkin_servers(headers: &HeaderMap, uri: &Uri) -> Option<Vec<String>> {
    if let Ok(raw) = std::env::var("SIGNAGE_PUBLIC_URL") {
        if let Some(url) = normalize_advertised_server_url(&raw) {
            return Some(vec![url]);
        }
    }
    request_origin_server_url(headers, uri).map(|url| vec![url])
}

pub(crate) async fn register_client(
    State(state): State<RuntimeState>,
    headers: HeaderMap,
    uri: Uri,
    Json(payload): Json<ClientRegisterRequest>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    let repository = state.client_repository();
    let hooks = state.cluster_hooks();
    validate_client_registration_display_count(payload.displays.len())?;
    validate_client_registration_payload(&payload)?;
    let client_auth_token = payload.client_auth_token.as_deref();
    if let Some(token) = client_auth_token {
        if !(32..=256).contains(&token.len()) || !token.is_ascii() {
            return Err((
                StatusCode::BAD_REQUEST,
                "invalid client authentication token".to_string(),
            ));
        }
    }
    let received_at = Utc::now();
    let now = received_at.to_rfc3339();
    let failed_servers = crate::cluster_hooks::normalize_failed_servers(&payload.failed_servers);
    let address = payload
        .address
        .or_else(request_peer_ip)
        .unwrap_or_else(|| "unknown".to_string());
    let name = payload
        .hostname
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| format!("Player {}", address));
    let id = payload
        .client_id
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| format!("player-{}", address.replace('.', "-")));
    let cached_auth = crate::heartbeat_buffer::lookup_client_auth(&repository, &id)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "client authentication lookup failed".to_string()))?;
    let stored_hash = cached_auth.token_hash.clone();
    let existing_client = cached_auth.exists;
    let was_enrolled = cached_auth.enrolled;
    let client_auth_token_hash = client_auth_token.map(hash_client_auth_token);
    if existing_client && stored_hash.is_none() {
        // Existing legacy rows without a token must be claimed through the
        // authenticated admin enrollment flow. Otherwise anyone who learns a
        // client ID can win the first-registration race and set its token.
        return Err((
            StatusCode::CONFLICT,
            "client requires authenticated administrator enrollment".to_string(),
        ));
    }
    match stored_hash.as_deref() {
        Some(expected_hash) => {
            let Some(provided_hash) = client_auth_token_hash.as_deref() else {
                return Err((StatusCode::UNAUTHORIZED, "client authentication token required".to_string()));
            };
            if provided_hash.as_bytes().ct_eq(expected_hash.as_bytes()).unwrap_u8() != 1 {
                return Err((StatusCode::UNAUTHORIZED, "invalid client authentication token".to_string()));
            }
        }
        None => {}
    }
    let role = payload.role.clone().unwrap_or_else(|| "player".to_string());
    let client_agent = payload.client_agent;
    let heartbeat_report = crate::cluster_hooks::HeartbeatReport {
        hostname: Some(name.clone()),
        address: Some(address.clone()),
        role: Some(role.clone()),
        version: payload.version.clone(),
        uptime_seconds: payload.uptime_seconds,
        cpu_usage: payload.cpu_usage,
        cpu_temp: payload.cpu_temp,
        memory_used: payload.memory_used,
        memory_total: payload.memory_total,
        disk_used: payload.disk_used,
        disk_total: payload.disk_total,
        active_layout_id: payload.active_layout_id.clone(),
        display_count: payload.displays.len(),
        client_agent,
        failed_servers: failed_servers.clone(),
    };
    let identity_source = payload
        .identity_source
        .as_deref()
        .unwrap_or(if client_agent {
            "persistent_client_id"
        } else {
            "legacy"
        });
    log::debug!(
        "client register: id={} address={} agent={} identity_source={}",
        id,
        address,
        client_agent,
        identity_source
    );

    let command_result = payload
        .last_command_result
        .as_ref()
        .map(command_result_metadata);
    let client_record = ClientRegistration {
        id: id.clone(),
        name,
        address,
        role,
        version: payload.version,
        uptime_seconds: payload.uptime_seconds.map(|v| v as i64),
        cpu_usage: payload.cpu_usage.map(|v| v as f64),
        cpu_temp: payload.cpu_temp.map(|v| v as f64),
        memory_used: payload.memory_used.map(|v| v as i64),
        memory_total: payload.memory_total.map(|v| v as i64),
        disk_used: payload.disk_used.map(|v| v as i64),
        disk_total: payload.disk_total.map(|v| v as i64),
        active_layout_id: payload.active_layout_id.clone(),
        last_seen: now.clone(),
        last_command_result: payload
            .last_command_result
            .as_ref()
            .map(sanitized_command_result)
            .and_then(|v| serde_json::to_string(&v).ok()),
        last_command_at: payload.last_command_at,
        installer_detected_max_displays: payload.installer_detected_max_displays,
        touch_binding: payload.touch_binding.as_ref().and_then(|v| serde_json::to_string(v).ok()),
        theme: payload.theme.clone(),
        max_displays: payload.max_displays,
        client_auth_token_hash,
    };
    let display_records = payload.displays.iter().map(|disp| ClientDisplayRegistration {
        display_index: disp.display_index,
        connector: disp.connector.clone(),
        label: disp.label.clone(),
        width: disp.width.map(|v| v as i64),
        height: disp.height.map(|v| v as i64),
        refresh_rate: disp.refresh_rate,
        enabled: disp.enabled,
        last_error: disp.last_error.clone(),
        display_key: disp.display_key.clone(),
                gpu: disp.gpu.clone(),
                gpu_driver: disp.gpu_driver.clone(),
                drm_device: disp.drm_device.clone(),
            }).collect::<Vec<_>>();
    let write_through = crate::heartbeat_buffer::requires_write_through(
        &cached_auth,
        &client_record,
        &display_records,
        payload.last_command_result.is_some(),
    );
    crate::heartbeat_buffer::record_heartbeat(&client_record, &display_records, write_through);
    if write_through {
        if let Err(_error) = repository
            .register_client(&client_record, &display_records)
            .await
        {
            if let Some((action, _ok)) = command_result.as_ref() {
                let _ = repository
                    .record_audit_event(
                        Some(&id),
                        Some("client"),
                        "client_command_result",
                        Some(&id),
                        "failure",
                        Some("heartbeat result persistence failed"),
                        &now,
                    )
                    .await;
                let _ = repository
                    .record_audit_event(
                        Some(&id),
                        Some("client"),
                        "client_command_ack",
                        Some(&id),
                        "failure",
                        Some(&format!("action={action}")),
                        &now,
                    )
                    .await;
            }
            crate::heartbeat_buffer::invalidate_client(&id);
            return Err(internal_server_error());
        }
        crate::heartbeat_buffer::remember_auth_after_write(
            &client_record,
            &display_records,
            was_enrolled,
        );
    }
    persist_register_watchdog(&repository, &id, payload.watchdog.as_ref()).await;
    persist_register_update_result(&repository, &id, payload.last_update_result.as_ref(), &now).await;
    persist_register_prefetch(&repository, &id, payload.prefetch.as_ref(), &now).await;
    persist_register_emergency(&repository, &id, payload.emergency).await;
    if let Some((action, ok)) = command_result.as_ref() {
        let outcome = if *ok { "success" } else { "failure" };
        let detail = format!("action={action}");
        let _ = repository
            .record_audit_event(
                Some(&id),
                Some("client"),
                "client_command_execute",
                Some(&id),
                outcome,
                Some(&detail),
                &now,
            )
            .await;
        let _ = repository
            .record_audit_event(
                Some(&id),
                Some("client"),
                "client_command_result",
                Some(&id),
                outcome,
                Some(&detail),
                &now,
            )
            .await;
        let _ = repository
            .record_audit_event(
                Some(&id),
                Some("client"),
                "client_command_ack",
                Some(&id),
                "success",
                Some(&detail),
                &now,
            )
            .await;
        if let Some(result) = payload.last_command_result.as_ref() {
            let command_id = result
                .get("command_id")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty() && value.len() <= 128);
            let finished_at = result
                .get("finished_at")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(now.as_str());
            let sanitized = sanitized_command_result(result);
            if let Ok(result_json) = serde_json::to_string(&sanitized) {
                let _ = repository
                    .finish_client_command_result(
                        &id,
                        command_id,
                        *ok,
                        &result_json,
                        finished_at,
                    )
                    .await;
            }
        }
    }
    if was_enrolled {
        let mut observations = nudge_registry().observed_layouts.lock().unwrap();
        // Registration is the only acknowledgement transport today. Clear the
        // previous value for this client/display before applying this heartbeat
        // so an omitted revision cannot leave a false old acknowledgement alive.
        observations.remove(&id);
        for display in &payload.displays {
            observations.remove(&format!("{}:{}", id, display.display_index));
        }
        if let (Some(layout_id), Some(revision)) = (
            payload.active_layout_id.as_ref(),
            payload.active_layout_revision.filter(|value| *value >= 0),
        ) {
            observations.insert(
                id.clone(),
                ObservedLayout {
                    layout_id: layout_id.clone(),
                    revision,
                    observed_at: now.clone(),
                },
            );
        }
        for display in &payload.displays {
            if let (Some(layout_id), Some(revision)) = (
                display.active_layout_id.as_ref().or(payload.active_layout_id.as_ref()),
                display.active_layout_revision.or(payload.active_layout_revision).filter(|value| *value >= 0),
            ) {
                observations.insert(
                    format!("{}:{}", id, display.display_index),
                    ObservedLayout {
                        layout_id: layout_id.clone(),
                        revision,
                        observed_at: now.clone(),
                    },
                );
            }
        }
        // Bound memory even if an unauthenticated caller submits arbitrary IDs.
        if observations.len() > 10_000 {
            observations.clear();
        }
    }

    hooks.on_heartbeat(&id, received_at, &heartbeat_report);
    if !failed_servers.is_empty() {
        hooks.on_primary_unreachable_report(&id, received_at, &failed_servers);
    }

    let policy = refresh_checkin_policy(&repository).await;
    if let Some(pending) = state.adoption().pending.consume(&id) {
        match repository.set_client_enrolled(&id).await {
            Ok(_) => {
                crate::heartbeat_buffer::invalidate_client(&id);
                crate::pg_notify::invalidate_client_auth(&id).await;
            }
            Err(error) => {
                log::error!("failed to auto-enroll adopted client {id}: {error}");
            }
        }
        if pending.site.is_some() || pending.building.is_some() {
            match repository
                .set_client_site_tags(&id, pending.site.as_deref(), pending.building.as_deref())
                .await
            {
                Ok(_) => {
                    crate::pg_notify::invalidate_client(&id).await;
                }
                Err(error) => {
                    log::error!("failed to persist adopted client site tags for {id}: {error}");
                }
            }
        }
    }
    if let Some(site_hint) = normalize_optional_client_site_hint(payload.site.as_deref()) {
        match repository.apply_client_site_hint(&id, &site_hint).await {
            Ok(true) => {
                crate::pg_notify::invalidate_client(&id).await;
            }
            Ok(false) => {}
            Err(error) => {
                log::error!("failed to apply client site hint for {id}: {error}");
            }
        }
    }
    let row = repository
        .get_registered_client(&id)
        .await
        .map_err(|_| internal_server_error())?;
    let info = load_registered_clients_from_rows(row.into_iter().collect())
        .into_iter()
        .next()
        .map(|mut info| {
            info.next_checkin_seconds = policy.next_checkin_seconds();
            info
        })
        .ok_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            "registered client not found".to_string(),
        ))?;
    let mut info = info;
    crate::client_updates::attach_update_rings(&repository, std::slice::from_mut(&mut info)).await;
    crate::client_updates::attach_last_update_results(&repository, std::slice::from_mut(&mut info)).await;
    crate::prefetch::attach_prefetch_status(&repository, std::slice::from_mut(&mut info)).await;
    let mut response = serde_json::to_value(&info).map_err(|_| internal_server_error())?;
    if let Some(servers) = standalone_checkin_servers(&headers, &uri) {
        response["servers"] = serde_json::json!(servers);
    }
    match crate::emergency::insert_emergency_field(&repository, &id, None, &mut response).await {
        Ok(true) => {
            response["next_checkin_seconds"] =
                serde_json::json!(crate::emergency::emergency_checkin_seconds());
        }
        Ok(false) => {}
        Err(error) => {
            log::warn!("emergency payload for register {id} failed: {error}");
            response["emergency"] = serde_json::Value::Null;
        }
    }
    hooks.on_checkin_response(
        &crate::cluster_hooks::CheckinClientContext {
            client_id: id,
            enrolled: was_enrolled,
            client_agent,
            site: info.site.clone(),
            building: info.building.clone(),
        },
        &mut response,
    );
    Ok(AxumJson(response))
}

fn collect_connected_clients_from_rows(rows: Vec<RegisteredClientRow>, run_search: bool) -> Vec<ConnectedClientInfo> {
    let local = get_system_status();
    let now = Utc::now().to_rfc3339();
    let show_server = std::env::var("RIPLEY_SHOW_SERVER_IN_CLIENTS")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes"))
        .unwrap_or(false);
    let mut clients: Vec<ConnectedClientInfo> = if show_server {
        vec![ConnectedClientInfo {
            id: format!("server-{}", local.hostname),
            pairing_code: client_pairing_code(&format!("server-{}", local.hostname)),
            name: local.hostname.clone(),
            address: local_ip().unwrap_or_else(|| "127.0.0.1".to_string()),
            role: "Server / Local Player".to_string(),
            status: "online".to_string(),
            enrolled: true,
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
            last_command_result: None,
            last_command_at: None,
            max_displays: Some(1),
            installer_detected_max_displays: Some(1),
            touch_binding: None,
            theme: None,
            uptime_seconds: Some(local.uptime_seconds),
            cpu_usage: Some(local.cpu_usage),
            memory_used: Some(local.memory_used),
            memory_total: Some(local.memory_total),
            disk_used: Some(local.disk_used),
            disk_total: Some(local.disk_total),
            active_layout_id: None,
            assigned_layout_id: None,
            last_seen: now.clone(),
            is_virtual: false,
            next_checkin_seconds: advertised_checkin_seconds(),
            site: None,
            building: None,
            update_ring: None,
            last_update_result: None,
            prefetch: None,
        }]
    } else {
        Vec::new()
    };

    clients.extend(load_registered_clients_from_rows(rows));

    if run_search {
        // Historical behavior pinged every address in each /24, then displayed
        // every neighbor as a "not enrolled" candidate. That was noisy and slow.
        // We now keep search passive/fast: read the current neighbor cache and
        // only include hosts that answer the Ripley player status endpoint below.
    }

    // Only show LAN discovery candidates that are actually running the Ripley
    // player client/renderer. Previously this listed every ARP neighbor as a
    // "not enrolled" candidate, which exposed unrelated phones, PCs, printers,
    // etc. Search still warms neighbor cache, but candidates must answer the
    // player renderer status endpoint with a Ripley client marker.
    for candidate in discover_ripley_client_candidates() {
        if clients
            .iter()
            .any(|c| c.id == candidate.id || c.address == candidate.address)
        {
            continue;
        }
        clients.push(candidate);
    }
    clients
}

fn load_registered_clients_from_rows(rows: Vec<RegisteredClientRow>) -> Vec<ConnectedClientInfo> {
    rows.into_iter()
        .map(|(
            id,
            name,
            address,
            role,
            version,
            uptime_seconds,
            cpu_usage,
            memory_used,
            memory_total,
            disk_used,
            disk_total,
            active_layout_id,
            assigned_layout_id,
            last_seen,
            enrolled,
            last_command_result,
            last_command_at,
            max_displays,
            installer_detected_max_displays,
            touch_binding,
            theme,
            is_virtual,
            site,
            building,
        )| ConnectedClientInfo {
            status: if is_virtual != 0 {
                "online".to_string()
            } else {
                client_status_from_last_seen(&last_seen)
            },
            pairing_code: client_pairing_code(&id),
            id,
            name,
            address,
            role,
            version,
            uptime_seconds: uptime_seconds.map(|v| v.max(0) as u64),
            cpu_usage,
            memory_used: memory_used.map(|v| v.max(0) as u64),
            memory_total: memory_total.map(|v| v.max(0) as u64),
            disk_used: disk_used.map(|v| v.max(0) as u64),
            disk_total: disk_total.map(|v| v.max(0) as u64),
            active_layout_id,
            assigned_layout_id,
            last_seen,
            enrolled: enrolled != 0,
            last_command_result: last_command_result
                .and_then(|s| serde_json::from_str(&s).ok()),
            last_command_at,
            max_displays,
            installer_detected_max_displays,
            touch_binding: touch_binding.and_then(|s| serde_json::from_str(&s).ok()),
            theme,
            is_virtual: is_virtual != 0,
            next_checkin_seconds: advertised_checkin_seconds(),
            site,
            building,
            update_ring: Some("stable".to_string()),
            last_update_result: None,
            prefetch: None,
        })
        .collect()
}

fn client_status_from_last_seen(last_seen: &str) -> String {
    let parsed = chrono::DateTime::parse_from_rfc3339(last_seen).map(|dt| dt.with_timezone(&Utc));
    if let Ok(seen) = parsed {
        let age = Utc::now().signed_duration_since(seen).num_seconds();
        let online = crate::checkin::online_threshold_secs();
        let stale = crate::checkin::stale_threshold_secs();
        if age <= online {
            "online".to_string()
        } else if age <= stale {
            "stale".to_string()
        } else {
            "offline".to_string()
        }
    } else {
        "unknown".to_string()
    }
}

fn request_peer_ip() -> Option<String> {
    std::env::var("REMOTE_ADDR").ok()
}

fn local_ip() -> Option<String> {
    let mut command = Command::new("hostname");
    command.arg("-I");
    let (status, bytes) = bounded_command_output(command, 4096, Duration::from_secs(30)).ok()?;
    if !status.success() {
        return None;
    }
    String::from_utf8_lossy(&bytes)
        .split_whitespace()
        .next()
        .map(str::to_string)
}

fn discover_neighbor_ips() -> Vec<String> {
    let mut ips = Vec::new();
    let mut command = Command::new("ip");
    command.args(["-4", "neigh", "show"]);
    if let Ok((status, bytes)) = bounded_command_output(command, 64 * 1024, Duration::from_secs(30)) {
        if !status.success() {
            return ips;
        }
        for line in String::from_utf8_lossy(&bytes).lines() {
            let Some(ip) = line.split_whitespace().next() else {
                continue;
            };
            if ip.parse::<std::net::Ipv4Addr>().is_ok()
                && !ips.iter().any(|candidate| candidate == ip)
            {
                ips.push(ip.to_string());
            }
        }
    }
    ips
}

/// Probe discovered LAN neighbors for the Ripley player renderer status API.
/// This prevents the UI from showing every random device on the subnet while
/// still allowing installed-but-not-yet-enrolled clients to announce themselves.
fn discover_ripley_client_candidates() -> Vec<ConnectedClientInfo> {
    let now = Utc::now().to_rfc3339();
    let mut out = Vec::new();
    for ip in discover_neighbor_ips() {
        for port in 3900..=3903 {
            if let Some(status) = probe_ripley_status(&ip, port) {
                let client_id = status
                    .get("client_id")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| format!("candidate-{}-{}", ip.replace('.', "-"), port));
                let hostname = status
                    .get("hostname")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                    .map(|v| v.to_string())
                    .or_else(|| reverse_name(&ip))
                    .unwrap_or_else(|| format!("Ripley Player {}", ip));
                let build = status
                    .get("build")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                    .map(|v| v.to_string());
                let display_index = status
                    .get("display_index")
                    .and_then(|v| v.as_i64())
                    .unwrap_or((port - 3900) as i64);
                let display_label = status
                    .get("display_label")
                    .and_then(|v| v.as_str())
                    .or_else(|| status.get("display_connector").and_then(|v| v.as_str()))
                    .unwrap_or("display");
                out.push(ConnectedClientInfo {
                    pairing_code: status
                        .get("pairing_code")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| client_pairing_code(&client_id)),
                    id: client_id,
                    name: format!("{} · {} {}", hostname, display_label, display_index),
                    address: ip.clone(),
                    role: "Ripley Player Client".to_string(),
                    status: "not enrolled".to_string(),
                    enrolled: false,
                    version: build,
                    uptime_seconds: None,
                    cpu_usage: None,
                    memory_used: None,
                    memory_total: None,
                    disk_used: None,
                    disk_total: None,
                    active_layout_id: status
                        .get("assigned_layout_id")
                        .and_then(|v| v.as_str())
                        .map(|v| v.to_string()),
                    assigned_layout_id: None,
                    last_command_result: None,
                    last_command_at: None,
                    max_displays: Some(1),
                    installer_detected_max_displays: Some(1),
                    touch_binding: status.get("touch_binding").cloned(),
                    theme: status.get("theme").and_then(|v| v.as_str()).map(|v| v.to_string()),
                    last_seen: status
                        .get("last_seen")
                        .and_then(|v| v.as_str())
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| now.clone()),
                    is_virtual: false,
                    next_checkin_seconds: advertised_checkin_seconds(),
                    site: None,
                    building: None,
                    update_ring: None,
                    last_update_result: None,
                    prefetch: None,
                });
                break;
            }
        }
    }
    out
}

fn probe_ripley_status(ip: &str, port: u16) -> Option<serde_json::Value> {
    let addr: SocketAddr = format!("{}:{}", ip, port).parse().ok()?;
    let timeout = Duration::from_millis(120);
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!(
        "GET /api/status.json HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\nAccept: application/json\r\n\r\n",
        ip, port
    );
    stream.write_all(req.as_bytes()).ok()?;
    let mut buf = Vec::new();
    stream.take(64 * 1024).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    if !text.starts_with("HTTP/1.0 200") && !text.starts_with("HTTP/1.1 200") {
        return None;
    }
    let body = text.split("\r\n\r\n").nth(1)?;
    let json: serde_json::Value = serde_json::from_str(body).ok()?;
    let has_marker = json
        .get("ripley_player_client")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || json.get("client_id").and_then(|v| v.as_str()).is_some()
        || json.get("server_url").and_then(|v| v.as_str()).is_some();
    if has_marker {
        Some(json)
    } else {
        None
    }
}

fn reverse_name(ip: &str) -> Option<String> {
    let mut command = Command::new("getent");
    command.args(["hosts", ip]);
    let (status, bytes) = bounded_command_output(command, 4096, Duration::from_secs(30)).ok()?;
    if !status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&bytes)
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("")
        .to_string();
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

mod addon_v2;
pub(crate) mod addon_camera;

#[cfg(test)]
mod characterization;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Widget, WidgetType};

    #[test]
    fn client_register_payload_accepts_optional_watchdog_and_legacy_omission() {
        let with_watchdog: ClientRegisterRequest = serde_json::from_value(serde_json::json!({
            "client_id": "watchdog-client",
            "hostname": "watchdog-client",
            "client_agent": true,
            "watchdog": {
                "displays": [{
                    "display": 0,
                    "health": "blank",
                    "since": "2026-12-27T06:00:00Z",
                    "last_recovery_at": "2026-12-27T06:03:00Z",
                    "recoveries_last_hour": 1,
                    "reason": "near-uniform frame"
                }],
                "updated_at": "2026-12-27T06:03:00Z"
            }
        }))
        .expect("register payload with watchdog");
        assert!(with_watchdog.watchdog.is_some());

        let legacy: ClientRegisterRequest = serde_json::from_value(serde_json::json!({
            "client_id": "legacy-client",
            "hostname": "legacy-client",
            "client_agent": true
        }))
        .expect("legacy register payload");
        assert!(legacy.watchdog.is_none());
    }

    #[test]
    fn client_site_tags_trim_blank_and_reject_overlong_values() {
        assert_eq!(
            normalize_client_site_tag(Some("  HQ  "), "site").unwrap(),
            Some("HQ".into())
        );
        assert_eq!(normalize_client_site_tag(Some("   "), "site").unwrap(), None);
        assert_eq!(normalize_client_site_tag(None, "building").unwrap(), None);
        assert!(normalize_client_site_tag(Some(&"x".repeat(65)), "site").is_err());
        assert!(normalize_client_site_tag(Some("HQ\nWest"), "site").is_err());
    }

    #[test]
    fn client_update_check_compares_full_semver_and_never_downgrades() {
        let (old, new) = ("a".repeat(64), "b".repeat(64));
        // Same digest: current.  Different digest: update, unless the client is already newer than the server.
        assert!(!client_update_required(&new, &new, None, "v0.1.13-rc.3"));
        assert!(client_update_required(&old, &new, None, "v0.1.13-rc.3"));
        assert!(client_update_required(&old, &new, Some("0.1.13-rc.2"), "v0.1.13-rc.3"));
        assert!(client_update_required(&old, &new, Some("0.1.13-rc.3"), "v0.1.13-rc.3"));
        assert!(!client_update_required(&old, &new, Some("0.1.13"), "v0.1.13-rc.3"), "final outranks its rc");
        assert!(!client_update_required(&old, &new, Some("0.1.14-rc.1"), "v0.1.13-rc.3"));
        assert!(client_update_required(&old, &new, Some("garbage"), "v0.1.13-rc.3"));
        assert!(client_update_required("", &new, None, "v0.1.13-rc.3"));
    }


    #[test]
    fn public_calendar_proxy_resolves_only_a_calendar_widget_source() {
        let layout = Layout {
            id: "layout-1".to_string(),
            name: "Calendar".to_string(),
            widgets: vec![Widget {
                id: "calendar-1".to_string(),
                widget_type: WidgetType::Calendar,
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
                z: 0,
                props: serde_json::json!({"ical_url": "https://calendar.example/events.ics"}),
            }],
            interactive: false,
            canvas_orientation: "landscape".to_string(),
            folder_id: None,
            page_type: "single".to_string(),
            timing_mode: "global".to_string(),
            duration: 15,
            shuffle: false,
            items: Vec::new(),
            created_at: String::new(),
            updated_at: String::new(),
            data_capture: None, interactive_theme: None, kind: "signage".into(), publish_at: None, expires_at: None,
        };

        assert_eq!(
            calendar_source_url(&layout, "calendar-1").as_deref(),
            Some("https://calendar.example/events.ics")
        );
        assert_eq!(calendar_source_url(&layout, "missing"), None);

        let mut public_layout = layout.clone();
        redact_calendar_sources(&mut public_layout);
        let public_props = &public_layout.widgets[0].props;
        assert!(public_props.get("ical_url").is_none());
        assert_eq!(public_props.get("_calendar_source_configured").and_then(serde_json::Value::as_bool), Some(true));
    }

    #[test]
    fn calendar_source_survives_redacted_layout_round_trip_but_explicit_clear_wins() {
        let existing = Layout {
            id: "layout-1".to_string(),
            name: "Calendar".to_string(),
            widgets: vec![Widget {
                id: "calendar-1".to_string(),
                widget_type: WidgetType::Calendar,
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
                z: 0,
                props: serde_json::json!({"ical_url": "https://calendar.example/events.ics"}),
            }],
            interactive: false,
            canvas_orientation: "landscape".to_string(),
            folder_id: None,
            page_type: "single".to_string(),
            timing_mode: "global".to_string(),
            duration: 15,
            shuffle: false,
            items: Vec::new(),
            created_at: String::new(),
            updated_at: String::new(),
            data_capture: None, interactive_theme: None, kind: "signage".into(), publish_at: None, expires_at: None,
        };
        let mut redacted = existing.clone();
        redact_calendar_sources(&mut redacted);
        preserve_calendar_sources(&existing, &mut redacted);
        assert_eq!(calendar_source_url(&redacted, "calendar-1").as_deref(), Some("https://calendar.example/events.ics"));

        let mut cleared = existing.clone();
        cleared.widgets[0].props["ical_url"] = serde_json::Value::String(String::new());
        preserve_calendar_sources(&existing, &mut cleared);
        assert_eq!(calendar_source_url(&cleared, "calendar-1"), None);
    }

    #[test]
    fn user_fields_are_bounded() {
        assert!(normalize_display_name("Operator").is_ok());
        assert!(normalize_display_name(&"x".repeat(MAX_USER_DISPLAY_NAME_BYTES + 1)).is_err());
        assert!(validate_password("short").is_err());
        assert!(validate_password(&"x".repeat(MAX_USER_PASSWORD_BYTES + 1)).is_err());
        assert!(validate_user_id("").is_err());
        assert!(validate_user_id(&"x".repeat(129)).is_err());
        assert!(validate_client_identifier("client-1").is_ok());
        assert!(validate_client_identifier("").is_err());
        assert!(validate_client_identifier(&"x".repeat(129)).is_err());
        assert!(validate_optional_layout_id(Some("layout-1")).is_ok());
        assert!(validate_optional_layout_id(Some("bad\nlayout")).is_err());
        assert!(validate_optional_layout_id(Some(&"x".repeat(257))).is_err());
        assert!(validate_timezone_identifier("America/New_York").is_ok());
        assert!(validate_timezone_identifier("../etc/passwd").is_err());
        assert!(validate_timezone_identifier(&"x".repeat(129)).is_err());
        assert!(validate_local_datetime("2026-10-25 12:34:56").is_ok());
        assert!(validate_local_datetime("2026-10-25 12:34:56\n").is_err());
        assert!(validate_local_datetime("not-a-date").is_err());
        assert!(validate_virtual_client_name("Lobby display").is_ok());
        assert!(validate_virtual_client_name("").is_err());
        assert!(validate_virtual_client_name(&"x".repeat(257)).is_err());
    }

    #[test]
    fn layout_folder_fields_are_bounded() {
        let valid = LayoutFolder {
            id: "folder-1".to_string(),
            name: "Operations".to_string(),
            parent_id: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        assert!(validate_layout_folder(&valid).is_ok());
        assert!(validate_layout_folder_id(&"x".repeat(129)).is_err());
        let mut oversized = valid;
        oversized.name = "x".repeat(257);
        assert!(validate_layout_folder(&oversized).is_err());
    }

    #[test]
    fn layout_payload_fields_are_bounded() {
        let valid = Layout {
            id: "layout-1".to_string(),
            name: "Lobby".to_string(),
            widgets: vec![crate::models::Widget {
                id: "widget-1".to_string(),
                widget_type: crate::models::WidgetType::Text,
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
                z: 0,
                props: serde_json::json!({"text": "Hello"}),
            }],
            interactive: false,
            canvas_orientation: "landscape".to_string(),
            folder_id: None,
            page_type: "single".to_string(),
            timing_mode: "global".to_string(),
            duration: 15,
            shuffle: false,
            items: Vec::new(),
            created_at: String::new(),
            updated_at: String::new(),
            data_capture: None, interactive_theme: None, kind: "signage".into(), publish_at: None, expires_at: None,
        };
        assert!(validate_layout_payload(&valid).is_ok());
        let mut oversized = valid;
        oversized.name = "x".repeat(257);
        assert!(validate_layout_payload(&oversized).is_err());
    }

    #[test]
    fn duplicate_widget_ids_are_rejected_before_the_layout_is_saved() {
        let widget = |id: &str| crate::models::Widget {
            id: id.to_string(),
            widget_type: crate::models::WidgetType::Text,
            x: 0.0,
            y: 0.0,
            w: 10.0,
            h: 10.0,
            z: 1,
            props: serde_json::json!({}),
        };
        let layout = Layout {
            id: "layout-1".to_string(),
            name: "Lobby".to_string(),
            widgets: vec![widget("same"), widget("same")],
            interactive: false,
            canvas_orientation: "landscape".to_string(),
            folder_id: None,
            page_type: "single".to_string(),
            timing_mode: "global".to_string(),
            duration: 15,
            shuffle: false,
            items: Vec::new(),
            created_at: String::new(),
            updated_at: String::new(),
            data_capture: None, interactive_theme: None, kind: "signage".into(), publish_at: None, expires_at: None,
        };
        let err = validate_layout_payload(&layout).unwrap_err();
        assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(err.1.contains("unique"));
    }

    #[test]
    fn scene_mutation_handlers_do_not_unwrap_reload_results() {
        let source = include_str!("api.rs");
        let start = source.find("async fn create_scene(").expect("create_scene handler");
        let end_offset = source[start..]
            .find("async fn update_scene(")
            .expect("update_scene boundary");
        let span = &source[start..start + end_offset];
        assert!(!span.contains(".unwrap()"), "create_scene reload must handle missing rows");

        let update_start = start + end_offset;
        let update_end_offset = source[update_start..]
            .find("async fn delete_scene(")
            .expect("delete_scene boundary");
        let update_span = &source[update_start..update_start + update_end_offset];
        assert!(!update_span.contains(".unwrap()"), "update_scene reload must handle missing rows");
    }

    #[test]
    fn player_log_messages_are_bounded_by_bytes() {
        let message = "x".repeat(MAX_PLAYER_LOG_MESSAGE_BYTES + 1);
        assert!(bounded_player_log_message(&message).len() <= MAX_PLAYER_LOG_MESSAGE_BYTES);
        let unicode_message = "é".repeat((MAX_PLAYER_LOG_MESSAGE_BYTES / 2) + 1);
        let bounded = bounded_player_log_message(&unicode_message);
        assert!(bounded.len() <= MAX_PLAYER_LOG_MESSAGE_BYTES);
        assert!(std::str::from_utf8(bounded.as_bytes()).is_ok());
        assert_eq!(bounded_player_log_message("before\nafter\t").as_str(), "beforeafter");
    }

    #[test]
    fn scene_list_ids_are_bounded() {
        let ids = (0..=MAX_SCENE_LIST_ENTRIES)
            .map(|index| format!("scene-{index}"))
            .collect();
        assert_eq!(bounded_scene_ids(ids).count(), MAX_SCENE_LIST_ENTRIES);
    }

    #[test]
    fn client_registration_display_lists_are_bounded() {
        assert!(validate_client_registration_display_count(
            MAX_CLIENT_REGISTRATION_DISPLAYS
        )
        .is_ok());
        let (status, error) = validate_client_registration_display_count(
            MAX_CLIENT_REGISTRATION_DISPLAYS + 1,
        )
        .expect_err("oversized client display list should fail");
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error, "too many client displays");
        assert!(validate_client_registration_text(Some("player-1"), 256, "hostname").is_ok());
        assert!(validate_client_registration_text(Some(&"x".repeat(257)), 256, "hostname").is_err());
        assert!(validate_client_registration_text(Some("bad\nname"), 256, "hostname").is_err());
    }

    #[test]
    fn display_state_assignments_are_bounded_before_persistence() {
        assert!(validate_display_state(&DisplayState {
            assignments: vec![DisplayAssignment {
                display: "DP-1".to_string(),
                layout_id: Some("layout-1".to_string()),
            }],
        })
        .is_ok());
        assert_eq!(
            validate_display_state(&DisplayState {
                assignments: (0..=MAX_DISPLAY_STATE_ASSIGNMENTS)
                    .map(|index| DisplayAssignment {
                        display: format!("display-{index}"),
                        layout_id: None,
                    })
                    .collect(),
            }),
            Err(StatusCode::BAD_REQUEST),
        );
        assert_eq!(
            validate_display_state(&DisplayState {
                assignments: vec![DisplayAssignment {
                    display: " ".to_string(),
                    layout_id: None,
                }],
            }),
            Err(StatusCode::BAD_REQUEST),
        );
        assert!(validate_display_identifier("DP-1").is_ok());
        assert_eq!(validate_display_identifier(""), Err(StatusCode::BAD_REQUEST));
        assert_eq!(
            validate_display_identifier(&"x".repeat(MAX_DISPLAY_NAME_BYTES + 1)),
            Err(StatusCode::BAD_REQUEST),
        );
    }

    #[test]
    fn client_touch_target_lists_are_bounded_before_filtering() {
        assert!(validate_client_touch_target_count(MAX_CLIENT_TOUCH_TARGET_INDEXES).is_ok());
        let (status, error) = validate_client_touch_target_count(MAX_CLIENT_TOUCH_TARGET_INDEXES + 1)
            .expect_err("oversized touch target list should fail");
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error, "too many touch target displays");
        assert!(validate_client_touch_text(Some("/dev/input/event0"), 4_096).is_ok());
        assert!(validate_client_touch_text(Some(&"x".repeat(4_097)), 4_096).is_err());
        assert!(validate_client_touch_text(Some("touch\nname"), 256).is_err());
    }

    #[test]
    fn client_themes_are_allowlisted() {
        for theme in ["default", "light", "classic"] {
            assert!(validate_client_theme(theme).is_ok());
        }
        let (status, error) = validate_client_theme("custom").expect_err("unknown theme should fail");
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error, "invalid client theme");
    }


    #[test]
    fn bulk_command_errors_are_opaque() {
        let (_, message) = command_queue_http_error("database path leaked".to_string());
        assert_eq!(message, "Internal server error");
        let (_, message) = command_queue_http_error("command_pending".to_string());
        assert_eq!(message, "A client command is already pending");
    }

    #[test]
    fn font_download_requests_are_bounded() {
        let valid = FontDownloadRequest {
            family: "Roboto".to_string(),
            weights: vec![400, 700],
        };
        assert!(validate_font_download_request(&valid).is_ok());
        let oversized = FontDownloadRequest {
            family: "Roboto".to_string(),
            weights: vec![400; MAX_FONT_DOWNLOAD_WEIGHTS + 1],
        };
        assert_eq!(
            validate_font_download_request(&oversized),
            Err((StatusCode::BAD_REQUEST, "invalid font download request".to_string()))
        );
    }


    #[test]
    fn scene_route_identifiers_are_bounded() {
        assert!(validate_scene_id("scene-1").is_ok());
        assert!(validate_scene_id("").is_err());
        assert!(validate_scene_id(&"x".repeat(129)).is_err());
    }

    #[test]
    fn scene_assignments_are_bounded_before_persistence() {
        let valid = SceneUpsertRequest {
            name: "scene".to_string(),
            description: None,
            assignments: vec![SceneDisplayAssignment {
                display_index: 0,
                layout_id: Some("layout-1".to_string()),
            }],
        };
        assert!(validate_scene_upsert(&valid).is_ok());
        let oversized = SceneUpsertRequest {
            name: "scene".to_string(),
            description: None,
            assignments: (0..=MAX_SCENE_ASSIGNMENTS)
                .map(|index| SceneDisplayAssignment {
                    display_index: (index % 64) as i64,
                    layout_id: None,
                })
                .collect(),
        };
        assert_eq!(
            validate_scene_upsert(&oversized),
            Err((StatusCode::BAD_REQUEST, "invalid scene assignments".to_string()))
        );
        assert_eq!(
            validate_scene_upsert(&SceneUpsertRequest {
                name: " ".to_string(),
                description: None,
                assignments: Vec::new(),
            }),
            Err((StatusCode::BAD_REQUEST, "invalid scene assignments".to_string()))
        );
    }


    #[test]
    fn client_display_paths_validate_indexes_and_layout_ids() {
        assert!(validate_client_display_index(0).is_ok());
        assert!(validate_client_display_index(63).is_ok());
        assert_eq!(
            validate_client_display_index(64),
            Err((StatusCode::BAD_REQUEST, "invalid display index".to_string()))
        );
        assert!(validate_optional_layout_id(Some("layout-1")).is_ok());
        assert_eq!(
            validate_optional_layout_id(Some(&"x".repeat(257))),
            Err((StatusCode::BAD_REQUEST, "invalid layout id".to_string()))
        );
    }


    #[test]
    fn widget_preset_asset_lists_are_bounded() {
        assert!(validate_widget_preset_asset_count(MAX_WIDGET_PRESET_ASSETS).is_ok());
        assert_eq!(
            validate_widget_preset_asset_count(MAX_WIDGET_PRESET_ASSETS + 1),
            Err((StatusCode::BAD_REQUEST, "too many widget preset assets".to_string()))
        );
    }


    #[test]
    fn widget_preset_asset_fields_are_bounded() {
        assert!(validate_widget_preset_asset("weather_icon", "0", "/uploads/icons/0.png").is_ok());
        let oversized_url = format!("/uploads/{}", "x".repeat(1_025));
        assert_eq!(
            validate_widget_preset_asset("weather_icon", "0", &oversized_url),
            Err((StatusCode::BAD_REQUEST, "Widget preset asset fields are too large".to_string()))
        );
    }


    #[test]
    fn layout_set_item_lists_are_bounded() {
        assert_eq!(validate_layout_set_item_count(MAX_LAYOUT_SET_ITEMS).is_ok(), true);
        assert_eq!(
            validate_layout_set_item_count(MAX_LAYOUT_SET_ITEMS + 1),
            Err(StatusCode::BAD_REQUEST)
        );
        assert!(validate_layout_set_id("set-1").is_ok());
        assert!(validate_layout_set_id("").is_err());
        assert!(validate_layout_set_id(&"x".repeat(129)).is_err());
        assert!(validate_template_id("template-1").is_ok());
        assert!(validate_template_id("").is_err());
        assert!(validate_template_id(&"x".repeat(129)).is_err());
        assert!(validate_template_id("template\n1").is_err());
    }

    #[test]
    fn mutation_id_lists_are_bounded() {
        let ids = vec![0_i64; MAX_MUTATION_IDS + 1];
        let (status, error) = validate_mutation_id_count(&ids, "too many ids")
            .expect_err("oversized mutation id list should fail");
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error, "too many ids");
    }

    #[test]
    fn bulk_command_client_ids_are_bounded() {
        let ids = vec!["client".to_string(); MAX_BULK_COMMAND_CLIENT_IDS + 1];
        let (status, error) = validate_bulk_command_client_ids(&ids)
            .expect_err("oversized bulk command client list should fail");
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error, "too many client ids");
        let invalid = vec!["".to_string()];
        assert!(validate_bulk_command_client_ids(&invalid).is_err());
        let oversized = vec!["x".repeat(129)];
        assert!(validate_bulk_command_client_ids(&oversized).is_err());
    }

    #[test]
    fn bounded_file_reader_rejects_oversized_files() {
        let path = std::env::temp_dir().join(format!("screentra-api-bound-{}", Uuid::new_v4()));
        fs::write(&path, vec![b'x'; 17]).unwrap();
        assert!(read_bounded_file(&path, 16).is_err());
        assert_eq!(read_bounded_file(&path, 17).unwrap().len(), 17);
        let _ = fs::remove_file(path);
    }

    #[tokio::test]
    async fn bounded_async_file_reader_rejects_oversized_files() {
        let path = std::env::temp_dir().join(format!("screentra-api-async-bound-{}", Uuid::new_v4()));
        fs::write(&path, vec![b'x'; 17]).unwrap();
        assert!(read_bounded_async_file(&path, 16).await.is_err());
        assert_eq!(read_bounded_async_file(&path, 17).await.unwrap().len(), 17);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn bounded_command_output_terminates_timed_out_process() {
        let mut command = Command::new("python3");
        command.args(["-c", "import time; time.sleep(5)"]);
        let error = bounded_command_output(command, 1024, Duration::from_millis(50))
            .expect_err("timed-out command should be terminated");
        assert!(error.contains("command exceeded its timeout"));
    }
    #[tokio::test]
    async fn bounded_async_command_output_rejects_oversized_stdout() {
        let mut command = tokio::process::Command::new("python3");
        command.args(["-c", "import sys; sys.stdout.write('x' * 70000)"]);
        let error = bounded_async_command_output(
            command,
            Vec::new(),
            1024,
            Duration::from_secs(5),
        )
        .await
        .expect_err("oversized command output should be rejected");
        assert!(error.contains("stdout exceeds its bound"));
    }

    #[tokio::test]
    async fn bounded_async_status_kills_timed_out_process() {
        let mut command = tokio::process::Command::new("python3");
        command.args(["-c", "import time; time.sleep(5)"]);
        let error = bounded_async_status(command, Duration::from_millis(50))
            .await
            .expect_err("timed-out status command should be terminated");
        assert!(error.contains("command exceeded its timeout"));
    }

    #[test]
    fn reverse_name_does_not_execute_shell_input() {
        let marker = std::env::temp_dir().join(format!("screentra-reverse-name-{}", Uuid::new_v4()));
        let malicious = format!("127.0.0.1; touch {}", marker.display());
        let _ = reverse_name(&malicious);
        assert!(!marker.exists());
    }

    #[test]
    fn addon_execution_approval_payloads_reject_unknown_fields() {
        let update: Result<CapabilityApprovalUpdate, _> = serde_json::from_str(
            r#"{"approved":[],"unexpected":true}"#,
        );
        assert!(update.is_err());

        let create: Result<CreateAddonExecutionApproval, _> = serde_json::from_str(
            r#"{
                "addon_id":"example.payload",
                "addon_version":"1.0.0",
                "artifact_digest":"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "request":{
                    "targets":["server"],
                    "server":{
                        "image":"registry.example/server",
                        "image_digest":"sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                        "memory_bytes":536870912,
                        "cpu_millis":1000,
                        "pids":128,
                        "writable_bytes":134217728
                    },
                    "client":null,
                    "capabilities":[]
                },
                "unexpected":true
            }"#,
        );
        assert!(create.is_err());
    }
    #[tokio::test]
    async fn addon_execution_approval_list_requires_admin() {
        let result = list_addon_execution_approvals(Extension(crate::middleware::AuthenticatedPrincipal {
            username: "operator".to_string(),
            role: "operator".to_string(),
        }))
        .await;
        assert_eq!(result.unwrap_err().0, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn addon_execution_approval_api_persists_review_and_revoke() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        let data_root = std::env::temp_dir().join(format!("screentra-addon-approval-api-{}", Uuid::new_v4()));
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_root);
        }
        let state = crate::test_db::runtime_state().await;
        let admin = crate::middleware::AuthenticatedPrincipal {
            username: "approval-admin".to_string(),
            role: "admin".to_string(),
        };
        let addon_id = "example.execution".to_string();
        let request = crate::addon_capabilities::AddonExecutionRequest {
            targets: vec![crate::addon_capabilities::ExecutionTarget::Client],
            server: None,
            client: Some(crate::addon_capabilities::AddonContainerSpec {
                image: "registry.example/execution".to_string(),
                image_digest: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                memory_bytes: 128 * 1024 * 1024,
                cpu_millis: 500,
                pids: 32,
                writable_bytes: 16 * 1024 * 1024,
            }),
            capabilities: vec![crate::addon_capabilities::AddonCapabilityRequest::camera(
                crate::addon_capabilities::ExecutionTarget::Client,
            )],
        };
        let created = create_addon_execution_approval(
            State(state.clone()),
            Extension(admin.clone()),
            AxumJson(CreateAddonExecutionApproval {
                addon_id: addon_id.clone(),
                addon_version: "1.0.0".to_string(),
                artifact_digest: "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
                request,
            }),
        )
        .await
        .expect("admin should create pending approval");
        assert_eq!(created.0.state, crate::addon_capabilities::ApprovalState::Pending);

        let updated = update_addon_execution_capabilities(
            State(state.clone()),
            Extension(admin.clone()),
            Path(addon_id.clone()),
            AxumJson(CapabilityApprovalUpdate { approved: vec![true] }),
        )
        .await
        .expect("admin should save capability decision");
        assert_eq!(updated.0.capability_approved, vec![true]);

        let approved = approve_addon_execution_approval(
            State(state.clone()),
            Extension(admin.clone()),
            Path(addon_id.clone()),
        )
        .await
        .expect("admin should approve execution");
        assert_eq!(approved.0.state, crate::addon_capabilities::ApprovalState::Approved);
        assert!(approved.0.can_start().is_ok());

        let revoked = revoke_addon_execution_approval(
            State(state),
            Extension(admin),
            Path(addon_id.clone()),
        )
        .await
        .expect("admin should revoke execution");
        assert_eq!(revoked.0.state, crate::addon_capabilities::ApprovalState::Revoked);
        assert!(revoked.0.can_start().is_err());

        let loaded = crate::addon_capabilities::AddonApprovalStore::load(&addon_id)
            .expect("revoked approval should persist");
        assert_eq!(loaded.state, crate::addon_capabilities::ApprovalState::Revoked);
        if let Some(value) = old_data_dir {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }
        let _ = std::fs::remove_dir_all(data_root);
    }

    #[tokio::test]
    async fn addon_execution_target_approval_is_persisted_independently() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        let data_root = std::env::temp_dir().join(format!("screentra-addon-target-api-{}", Uuid::new_v4()));
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_root);
        }
        let state = crate::test_db::runtime_state().await;
        let admin = crate::middleware::AuthenticatedPrincipal {
            username: "target-admin".to_string(),
            role: "admin".to_string(),
        };
        let addon_id = "example.dual-api".to_string();
        let request = crate::addon_capabilities::AddonExecutionRequest {
            targets: vec![
                crate::addon_capabilities::ExecutionTarget::Server,
                crate::addon_capabilities::ExecutionTarget::Client,
            ],
            server: Some(crate::addon_capabilities::AddonContainerSpec {
                image: "registry.example/server".to_string(),
                image_digest: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                memory_bytes: 128 * 1024 * 1024,
                cpu_millis: 500,
                pids: 32,
                writable_bytes: 16 * 1024 * 1024,
            }),
            client: Some(crate::addon_capabilities::AddonContainerSpec {
                image: "registry.example/client".to_string(),
                image_digest: "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
                memory_bytes: 128 * 1024 * 1024,
                cpu_millis: 500,
                pids: 32,
                writable_bytes: 16 * 1024 * 1024,
            }),
            capabilities: vec![
                crate::addon_capabilities::AddonCapabilityRequest::host_api_read(
                    crate::addon_capabilities::ExecutionTarget::Server,
                    "clients",
                ),
                crate::addon_capabilities::AddonCapabilityRequest::camera(
                    crate::addon_capabilities::ExecutionTarget::Client,
                ),
            ],
        };
        let _ = create_addon_execution_approval(
            State(state.clone()),
            Extension(admin.clone()),
            AxumJson(CreateAddonExecutionApproval {
                addon_id: addon_id.clone(),
                addon_version: "1.0.0".to_string(),
                artifact_digest: "sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc".to_string(),
                request,
            }),
        )
        .await
        .expect("admin should create dual-target approval");
        let _ = update_addon_execution_capabilities(
            State(state.clone()),
            Extension(admin.clone()),
            Path(addon_id.clone()),
            AxumJson(CapabilityApprovalUpdate { approved: vec![true, true] }),
        )
        .await
        .expect("admin should approve both requested capabilities");

        let server_approved = approve_addon_execution_target(
            State(state.clone()),
            Extension(admin.clone()),
            Path((addon_id.clone(), "server".to_string())),
        )
        .await
        .expect("server target approval should persist");
        assert_eq!(server_approved.0.target_approved, vec![true, false]);
        assert!(server_approved.0.can_start_for_target(crate::addon_capabilities::ExecutionTarget::Server).is_ok());
        assert_eq!(
            server_approved.0.can_start_for_target(crate::addon_capabilities::ExecutionTarget::Client),
            Err(crate::addon_capabilities::ApprovalError::TargetNotApproved)
        );

        let client_approved = approve_addon_execution_target(
            State(state.clone()),
            Extension(admin.clone()),
            Path((addon_id.clone(), "client".to_string())),
        )
        .await
        .expect("client target approval should persist independently");
        assert_eq!(client_approved.0.target_approved, vec![true, true]);

        let server_revoked = revoke_addon_execution_target(
            State(state.clone()),
            Extension(admin),
            Path((addon_id.clone(), "server".to_string())),
        )
        .await
        .expect("server target revocation should persist independently");
        assert_eq!(server_revoked.0.target_approved, vec![false, true]);
        assert_eq!(
            server_revoked.0.can_start_for_target(crate::addon_capabilities::ExecutionTarget::Server),
            Err(crate::addon_capabilities::ApprovalError::TargetNotApproved)
        );
        assert!(server_revoked.0.can_start_for_target(crate::addon_capabilities::ExecutionTarget::Client).is_ok());
        let loaded = crate::addon_capabilities::AddonApprovalStore::load(&addon_id)
            .expect("target decisions should persist");
        assert_eq!(loaded.target_approved, vec![false, true]);

        if let Some(value) = old_data_dir {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }
        let _ = std::fs::remove_dir_all(data_root);
    }

    #[test]
    fn repository_backend_requires_an_explicit_value() {
        assert_eq!(
            repository_backend_from_value(Some("postgres")),
            Ok(RepositoryBackend::Postgres)
        );
        assert_eq!(repository_backend_from_value(None), Ok(RepositoryBackend::Postgres));
        let sqlite = repository_backend_from_value(Some("sqlite"))
            .expect_err("the removed SQLite backend must fail closed");
        assert!(sqlite.contains("no longer supported") && sqlite.contains("migrate_sqlite_to_postgres.py"));
        assert!(repository_backend_from_value(Some("POSTGRES"))
            .expect_err("unknown backend must fail closed")
            .contains("must be 'postgres'"));
    }

    #[test]
    fn client_pairing_code_is_stable_six_digits_and_id_specific() {
        let first = client_pairing_code("client-a");
        assert_eq!(first, client_pairing_code("client-a"));
        assert_eq!(first.len(), 6);
        assert!(first.bytes().all(|byte| byte.is_ascii_digit()));
        assert_ne!(first, client_pairing_code("client-b"));
    }

    #[test]
    fn client_command_policy_rejects_unknown_actions_and_oversized_payloads() {
        assert!(validate_client_command("reload_layout", None).is_ok());
        assert!(validate_client_command("restart_client", None).is_ok());
        assert!(validate_client_command("pull_logs", None).is_ok());
        assert!(validate_client_command("clear_cache", None).is_ok());
        assert!(validate_client_command("start_display_preview", Some(&serde_json::json!({"display_index": 0, "duration_seconds": 30}))).is_ok());
        assert!(validate_client_command("stop_display_preview", Some(&serde_json::json!({"display_index": 0}))).is_ok());
        assert!(validate_client_command("run_shell", None).is_err());
        assert!(validate_client_command(
            "reload_layout",
            Some(&serde_json::json!("not an object"))
        )
        .is_err());
        let oversized = serde_json::json!({"data": "x".repeat(70_000)});
        assert!(validate_client_command("refresh_cache", Some(&oversized)).is_err());
        assert!(validate_client_command(&"x".repeat(65), None).is_err());
    }

    #[test]
    fn client_service_contract_is_bounded_identity_bound_and_inert() {
        assert!(validate_client_command_for_client(
            "client-a",
            "client_service_status",
            Some(&serde_json::json!({"service_id": "speech-to-text"})),
        )
        .is_ok());
        assert!(validate_client_command_for_client(
            "client-a",
            "client_service_rollback_request",
            Some(&serde_json::json!({
                "service_id": "speech-to-text",
                "activation_id": "activation-1",
                "target_version": "1.0.0",
                "reason": "operator-request",
            })),
        )
        .is_ok());
        assert!(validate_client_command_for_client(
            "client-a",
            "client_service_status",
            Some(&serde_json::json!({"client_id": "client-b"})),
        )
        .is_err());
        assert!(validate_client_command_for_client(
            "client-a",
            "client_service_status",
            None,
        )
        .is_err());
        for status_payload in [
            serde_json::json!({"service_id": "speech/to-text"}),
            serde_json::json!({"service_id": "Password-service"}),
            serde_json::json!({"service_id": "speech-to-text", "health": true}),
            serde_json::json!({"service_id": "x".repeat(65)}),
        ] {
            assert!(validate_client_command_for_client(
                "client-a",
                "client_service_status",
                Some(&status_payload),
            )
            .is_err());
        }
        assert!(validate_client_command_for_client(
            "client-a",
            "client_service_rollback_request",
            Some(&serde_json::json!({"service_id": "speech-to-text"})),
        )
        .is_err());
        for action in [
            "client_service_start",
            "client_service_stop",
            "client_service_update",
            "client_service_rollback",
        ] {
            assert!(validate_client_command_for_client("client-a", action, None).is_err());
        }

        let transcribe = serde_json::json!({
            "service_id": "speech-to-text",
            "request_id": "request-001",
            "push_to_talk": true,
        });
        assert!(validate_client_command_for_client(
            "client-a",
            "client_service_transcribe_request",
            Some(&transcribe),
        )
        .is_ok());
        for payload in [
            serde_json::json!({"service_id": "speech-to-text", "request_id": "request-001"}),
            serde_json::json!({"service_id": "speech-to-text", "request_id": "request-001", "push_to_talk": "true"}),
            serde_json::json!({"service_id": "speech-to-text", "request_id": "request-001", "push_to_talk": false}),
            serde_json::json!({"service_id": "x".repeat(65), "request_id": "request-001", "push_to_talk": true}),
            serde_json::json!({"service_id": "password-token", "request_id": "request-001", "push_to_talk": true}),
            serde_json::json!({"service_id": "speech-to-text", "request_id": "token-1", "push_to_talk": true}),
            serde_json::json!({"service_id": "speech/to-text", "request_id": "request-001", "push_to_talk": true}),
            serde_json::json!({"service_id": "speech-to-text", "request_id": "request 001", "push_to_talk": true}),
            serde_json::json!({"service_id": "speech-to-text", "request_id": "request-001", "push_to_talk": true, "audio": "raw"}),
            serde_json::json!({"service_id": "speech-to-text", "request_id": "x".repeat(129), "push_to_talk": true}),
        ] {
            assert!(validate_client_command_for_client(
                "client-a",
                "client_service_transcribe_request",
                Some(&payload),
            )
            .is_err());
        }
    }

    #[tokio::test]
    async fn addon_storage_handlers_enforce_admin_and_round_trip() {
        let repository = AddonStorageRepository::Postgres(crate::test_db::store().await);
        let admin = crate::middleware::AuthenticatedPrincipal {
            username: "storage-admin".to_string(),
            role: "admin".to_string(),
        };
        let viewer = crate::middleware::AuthenticatedPrincipal {
            username: "storage-viewer".to_string(),
            role: "viewer".to_string(),
        };
        let addon_id = "example.storage".to_string();
        let storage_key = "settings".to_string();
        let value = serde_json::json!({"enabled": true, "refresh_secs": 30});

        let saved = set_addon_storage(
            State(repository.clone()),
            Extension(admin.clone()),
            Path((addon_id.clone(), storage_key.clone())),
            AxumJson(value.clone()),
        )
        .await
        .expect("admin should save addon storage");
        assert_eq!(saved.0, value);

        let fetched = get_addon_storage(
            State(repository.clone()),
            Extension(admin.clone()),
            Path((addon_id.clone(), storage_key.clone())),
        )
        .await
        .expect("admin should read addon storage");
        assert_eq!(fetched.0, value);

        let forbidden = get_addon_storage(
            State(repository.clone()),
            Extension(viewer),
            Path((addon_id.clone(), storage_key.clone())),
        )
        .await
        .expect_err("non-admin must not read addon storage");
        assert_eq!(forbidden.0, StatusCode::FORBIDDEN);

        let invalid = get_addon_storage(
            State(repository.clone()),
            Extension(admin.clone()),
            Path(("../other-addon".to_string(), storage_key.clone())),
        )
        .await
        .expect_err("traversal namespace must be rejected");
        assert_eq!(invalid.0, StatusCode::BAD_REQUEST);

        let deleted = delete_addon_storage(
            State(repository.clone()),
            Extension(admin.clone()),
            Path((addon_id.clone(), storage_key.clone())),
        )
        .await
        .expect("admin should delete addon storage");
        assert_eq!(deleted.0["deleted"], true);

        let missing = get_addon_storage(
            State(repository),
            Extension(admin),
            Path((addon_id, storage_key)),
        )
        .await
        .expect_err("deleted addon storage should be absent");
        assert_eq!(missing.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn client_addon_status_http_round_trip_uses_postgres() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let root = std::env::temp_dir().join(format!(
            "screentra-client-addon-status-http-{}",
            Uuid::new_v4()
        ));
        let data_root = root.join("data");
        std::fs::create_dir_all(&data_root).unwrap();
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        let old_allow_default = std::env::var_os("SIGNAGE_ALLOW_DEFAULT_PASSWORD");
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_root);
            std::env::set_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD", "1");
        }

        let repository = crate::test_db::repo().await;
        let token = "a".repeat(32);
        repository
            .register_client(
                &ClientRegistration {
                    id: "status-client".into(),
                    name: "Status client".into(),
                    address: "127.0.0.1".into(),
                    role: "player".into(),
                    version: None,
                    uptime_seconds: None,
                    cpu_usage: None,
                    cpu_temp: None,
                    memory_used: None,
                    memory_total: None,
                    disk_used: None,
                    disk_total: None,
                    active_layout_id: None,
                    last_seen: "2026-12-26T00:00:00Z".into(),
                    last_command_result: None,
                    last_command_at: None,
                    installer_detected_max_displays: None,
                    touch_binding: None,
                    theme: None,
                    max_displays: None,
                    client_auth_token_hash: Some(hash_client_auth_token(&token)),
                },
                &[],
            )
            .await
            .expect("register client");

        let auth = crate::auth::AuthState::from_env();
        let mut headers = HeaderMap::new();
        headers.insert(
            "X-SCREENTRA-CLIENT-TOKEN",
            token.parse().expect("client token header"),
        );
        let report = ClientAddonStatusReport {
            at: Some("2026-12-26T12:00:00Z".to_string()),
            addons: vec![crate::addons::ClientAddonStatus {
                id: "example.weather".to_string(),
                version: Some("1.0.0".to_string()),
                state: "verified".to_string(),
                entrypoint: Some("client/index.js".to_string()),
                error: None,
            }],
            capabilities: Vec::new(),
            services: Vec::new(),
            error: None,
        };

        let saved = post_client_addon_status(
            State(repository.clone()),
            Extension(auth.clone()),
            headers.clone(),
            Path("status-client".to_string()),
            Json(report),
        )
        .await
        .expect("client should save addon status");
        assert_eq!(saved.0["saved"], true);
        assert!(!data_root.join("addon-client-status").exists());

        let listed = get_client_addons(
            State(repository.clone()),
            Extension(auth),
            headers,
            Path("status-client".to_string()),
        )
        .await
        .expect("client should read addon inventory");
        assert_eq!(listed.0["client_id"], "status-client");
        assert_eq!(listed.0["status"]["report"]["addons"][0]["state"], "verified");

        let store = crate::state_store::StateStore::new(repository.postgres_store());
        assert!(store
            .get_client_addon_status("status-client")
            .await
            .unwrap()
            .is_some());

        repository
            .delete_client("status-client")
            .await
            .expect("delete client");
        assert!(store
            .get_client_addon_status("status-client")
            .await
            .unwrap()
            .is_none());

        if let Some(value) = old_data_dir {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }
        if let Some(value) = old_allow_default {
            unsafe {
                std::env::set_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD");
            }
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn trusted_service_compat_shims_are_admin_only_and_report_unavailable() {
        let viewer = crate::middleware::AuthenticatedPrincipal {
            username: "stage-viewer".to_string(),
            role: "viewer".to_string(),
        };
        let admin = crate::middleware::AuthenticatedPrincipal {
            username: "stage-admin".to_string(),
            role: "admin".to_string(),
        };
        assert_eq!(
            list_trusted_service_stages(Extension(viewer.clone())).await.unwrap_err().0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            list_trusted_service_runtime(Extension(viewer.clone())).await.unwrap_err().0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            trusted_service_unavailable(Extension(viewer)).await.unwrap_err().0,
            StatusCode::FORBIDDEN
        );
        assert!(list_trusted_service_stages(Extension(admin.clone())).await.unwrap().0.is_empty());
        assert!(list_trusted_service_runtime(Extension(admin.clone())).await.unwrap().0.is_empty());
        let (status, message) = trusted_service_unavailable(Extension(admin)).await.unwrap_err();
        assert_eq!(status, StatusCode::GONE);
        assert!(message.contains("not available"));
    }

    #[test]
    fn virtual_clients_are_not_classified_as_stale_or_pending_after_publish() {
        assert_eq!(
            effective_client_display_status(true, true, "1970-01-01T00:00:00Z"),
            "online"
        );
        assert_eq!(
            effective_client_display_status(true, false, "1970-01-01T00:00:00Z"),
            "disconnected"
        );
        assert_eq!(effective_observed_revision(true, 7, None), Some(7));
        assert_eq!(effective_observed_revision(false, 7, None), None);
        assert_eq!(effective_observed_revision(false, 7, Some(6)), Some(6));
        assert_eq!(effective_observed_revision(true, 0, None), None);
    }

    #[test]
    fn client_auth_token_matching_accepts_own_token_and_rejects_invalid_or_other_client_tokens() {
        let token_a = String::from_utf8(vec![b'a'; 40]).unwrap();
        let token_b = String::from_utf8(vec![b'b'; 40]).unwrap();
        let hash_a = hash_client_auth_token(&token_a);
        let hash_b = hash_client_auth_token(&token_b);
        assert!(client_auth_token_matches(&hash_a, &token_a));
        assert!(!client_auth_token_matches(&hash_a, &token_b));
        assert!(!client_auth_token_matches(&hash_b, &token_a));
        assert!(!client_auth_token_matches(&hash_a, "invalid"));
    }

    #[test]
    fn widget_preset_fields_are_bounded() {
        assert!(validate_widget_preset_fields(
            "Weather defaults",
            "weather",
            &serde_json::json!({"rows": 2}),
        )
        .is_ok());
        assert_eq!(
            validate_widget_preset_fields(" ", "weather", &serde_json::json!({})),
            Err((StatusCode::BAD_REQUEST, "invalid widget preset name".to_string()))
        );
        assert_eq!(
            validate_widget_preset_fields(
                "Weather defaults",
                "weather",
                &serde_json::json!({"data": "x".repeat(MAX_WIDGET_PRESET_PROPS_BYTES)}),
            ),
            Err((StatusCode::PAYLOAD_TOO_LARGE, "widget preset properties are too large".to_string()))
        );
        assert!(validate_widget_preset_id("preset-1").is_ok());
        assert!(validate_widget_preset_id("").is_err());
        assert!(validate_widget_preset_id(&"x".repeat(129)).is_err());
        assert!(validate_widget_preset_id("preset\n1").is_err());
    }


    /// Widget templates are allowed for the "complex" widget types
    /// (weather, calendar, webpage/embed) and forbidden for the
    /// simple atomic ones (text, image, video, clock, date, datetime,
    /// countdown). This pins the contract so the dropdown options in
    /// index.html and the server's RESTRICTED_PRESET_TYPES stay in
    /// sync with the Widget Templates editor's intended scope.
    #[test]
    fn validate_preset_type_matches_documented_scope() {
        // Allowed: the four "complex" widget types.
        for t in ["weather", "calendar", "news", "webpage"] {
            assert!(
                validate_preset_type(t).is_ok(),
                "preset type {t:?} should be allowed"
            );
        }
        // Forbidden: the seven atomic widget types.
        for t in ["text", "image", "video", "clock", "date", "datetime", "countdown"] {
            assert!(
                validate_preset_type(t).is_err(),
                "preset type {t:?} should be rejected"
            );
        }
    }

    #[test]
    fn uploads_dir_accepts_allowlisted_categories() {
        for c in ["images", "videos", "audio", "templates", "icons", "misc"] {
            let d = uploads_dir(c).expect("should accept");
            assert!(d.ends_with(c), "category {} should yield {:?}", c, d);
        }
    }

    #[tokio::test]
    async fn hashed_upload_urls_are_immutable_and_aliases_keep_current_caching() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        let data_root = std::env::temp_dir().join(format!("screentra-serve-hash-{}", Uuid::new_v4()));
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_root);
        }
        std::fs::create_dir_all(data_root.join("uploads/images")).unwrap();
        std::fs::create_dir_all(data_root.join("trash")).unwrap();
        let state = crate::test_db::runtime_state().await;
        crate::media_catalog::store_hashed_bytes(
            &state.postgres_store(),
            "images",
            "alias.png",
            Some("photo.png"),
            "png",
            b"serve-bytes",
        )
        .await
        .unwrap();
        let stored = format!(
            "{}.png",
            crate::media_catalog::sha256_bytes(b"serve-bytes")
        );

        let hashed_request = axum::http::Request::builder()
            .uri(format!("/uploads/images/{stored}"))
            .body(Body::empty())
            .unwrap();
        let hashed = serve_upload(State(state.clone()), hashed_request).await;
        assert_eq!(hashed.status(), StatusCode::OK);
        assert_eq!(
            hashed
                .headers()
                .get(axum::http::header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("public, max-age=31536000, immutable")
        );

        let alias_request = axum::http::Request::builder()
            .uri("/uploads/images/alias.png")
            .body(Body::empty())
            .unwrap();
        let alias = serve_upload(State(state.clone()), alias_request).await;
        assert_eq!(alias.status(), StatusCode::OK);
        assert_ne!(
            alias
                .headers()
                .get(axum::http::header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("public, max-age=31536000, immutable")
        );
        let alias_bytes = axum::body::to_bytes(alias.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(&alias_bytes[..], b"serve-bytes");

        std::fs::create_dir_all(data_root.join("uploads/fonts")).unwrap();
        std::fs::write(data_root.join("uploads/fonts/roboto-400.woff2"), b"font").unwrap();
        let font_request = axum::http::Request::builder()
            .uri("/uploads/fonts/roboto-400.woff2")
            .body(Body::empty())
            .unwrap();
        let font = serve_upload(State(state), font_request).await;
        assert_eq!(font.status(), StatusCode::OK);

        if let Some(value) = old_data_dir {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }
        let _ = std::fs::remove_dir_all(data_root);
    }

    #[test]
    fn public_uploads_reject_active_content_and_force_safe_serving_policy() {
        for name in ["page.html", "script.js", "module.mjs", "style.css", "image.svg", "payload.wasm"] {
            assert!(is_active_upload_name(name), "must classify {name} as active content");
        }
        for name in ["photo.png", "movie.mp4", "font.woff2", "sound.ogg"] {
            assert!(!is_active_upload_name(name), "must allow inert asset {name}");
        }
    }

    #[test]
    fn uploads_dir_rejects_traversal_and_unknowns() {
        for bad in [
            "..", "../etc", "..\\foo", "/etc", "", "  ", "foo/bar", "foo\\bar", ".", "..\u{0}",
        ] {
            assert!(
                uploads_dir(bad).is_err(),
                "should reject {:?} but accepted",
                bad
            );
        }
    }

    #[test]
    fn widget_preset_props_normalizes_exported_props_json_string() {
        let props = normalize_widget_preset_props(Some(serde_json::Value::String(
            r#"{"template_elements":[{"type":"text"}],"template_width":800}"#.to_string(),
        )))
        .expect("exported props_json string should parse");
        assert!(props.is_object());
        assert_eq!(
            props
                .get("template_elements")
                .and_then(|v| v.as_array())
                .map(|a| a.len()),
            Some(1)
        );
        assert_eq!(
            props.get("template_width").and_then(|v| v.as_i64()),
            Some(800)
        );
    }

    #[test]
    fn widget_preset_export_shape_is_new_code_only() {
        let props = normalize_widget_preset_props(Some(serde_json::Value::String(
            r#"{"template_elements":[{"type":"shape"}],"template_height":480}"#.to_string(),
        )))
        .expect("props_json string should parse for export");
        let preset_export = serde_json::json!({
            "name": "portable",
            "widget_type": "weather",
            "props": props,
            "assets": []
        });
        assert!(preset_export.get("props_json").is_none());
        let props = preset_export.get("props").expect("props present");
        assert!(props.is_object(), "exported props must be a JSON object");
        assert_eq!(
            props
                .get("template_elements")
                .and_then(|v| v.as_array())
                .map(|a| a.len()),
            Some(1)
        );
    }

    #[test]
    fn widget_preset_assets_fall_back_to_custom_icons() {
        let props = serde_json::json!({
            "custom_icons": {
                "0": "/uploads/images/clear.png",
                "45": "/uploads/icons/fog.svg",
                "bad": ""
            }
        });
        let assets = widget_preset_assets_from_export(None, &props);
        let arr = assets.as_array().expect("assets array");
        assert_eq!(arr.len(), 2);
        assert_eq!(
            arr[0].get("kind").and_then(|v| v.as_str()),
            Some("weather_icon")
        );
        assert!(arr
            .iter()
            .any(|a| a.get("key").and_then(|v| v.as_str()) == Some("0")));
        assert!(arr
            .iter()
            .any(|a| a.get("key").and_then(|v| v.as_str()) == Some("45")));
    }

    #[test]
    fn widget_preset_assets_prefer_explicit_assets() {
        let props = serde_json::json!({
            "custom_icons": { "0": "/uploads/images/clear.png" }
        });
        let assets = widget_preset_assets_from_export(
            Some(serde_json::json!([
                {"kind":"weather_icon","key":"61","url":"/uploads/images/rain.png"}
            ])),
            &props,
        );
        let arr = assets.as_array().expect("assets array");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0].get("key").and_then(|v| v.as_str()), Some("61"));
    }

    #[test]
    fn widget_preset_props_accepts_object_and_rejects_non_object() {
        let props = normalize_widget_preset_props(Some(serde_json::json!({
            "template_elements": [],
            "template_width": 640,
        })))
        .expect("object props should be accepted");
        assert_eq!(
            props.get("template_width").and_then(|v| v.as_i64()),
            Some(640)
        );

        assert!(normalize_widget_preset_props(Some(serde_json::json!([]))).is_err());
        assert!(
            normalize_widget_preset_props(Some(serde_json::Value::String("[]".to_string())))
                .is_err()
        );
    }

    #[test]
    fn safe_filename_strips_path_components() {
        for (input, expected) in [
            ("hello.txt", "hello.txt"),
            ("../escape.txt", "escape.txt"),
            ("a/b/c.png", "c.png"),
            ("..\\windows.png", "windows.png"),
            ("plain", "plain"),
        ] {
            let got = safe_filename(input).expect("should accept");
            assert_eq!(got, expected, "input={:?}", input);
        }
    }

    #[test]
    fn safe_filename_normalizes_slash_prefix() {
        // Path components before the basename are stripped: "/foo" -> "foo".
        // This is intentional behavior so simple uploads do not 400.
        assert_eq!(safe_filename("/foo").unwrap(), "foo");
        assert_eq!(safe_filename("a/b/foo").unwrap(), "foo");
    }

    #[test]
    fn safe_filename_rejects_empty_and_traversal_only() {
        for bad in ["", ".", "..", "/", "\\", "\u{0010}"] {
            assert!(safe_filename(bad).is_err(), "should reject {:?}", bad);
        }
    }

    #[test]
    fn safe_filename_rejects_oversized_names() {
        assert!(safe_filename(&"x".repeat(MAX_UPLOAD_FILENAME_BYTES + 1)).is_err());
    }

    #[test]
    fn safe_filename_rejects_nul_and_control_bytes() {
        for bad in ["ok\u{0}.txt", "ok\n.txt", "ok\t.txt"] {
            assert!(safe_filename(bad).is_err(), "should reject {:?}", bad);
        }
    }
    #[test]
    fn google_sync_payload_fields_are_bounded_and_allowlisted() {
        let valid = SyncToGooglePayload {
            ids: Some(vec![1, 2]),
            layout_id: Some("layout-1".to_string()),
            action: "sync_specific".to_string(),
            spreadsheet_id: Some("sheet-1".to_string()),
        };
        assert!(validate_sync_to_google_payload(&valid).is_ok());
        assert!(validate_sync_to_google_payload(&SyncToGooglePayload {
            action: "unexpected".to_string(),
            ..valid
        })
        .is_err());
        assert!(validate_sync_to_google_payload(&SyncToGooglePayload {
            action: "sync_specific".to_string(),
            layout_id: Some("x".repeat(257)),
            ..Default::default()
        })
        .is_err());
        assert!(validate_sync_to_google_payload(&SyncToGooglePayload {
            action: "sync_specific".to_string(),
            spreadsheet_id: Some("x".repeat(MAX_SYNC_SPREADSHEET_ID_BYTES + 1)),
            ..Default::default()
        })
        .is_err());
        assert!(validate_interactive_submission_ids(&[1, 2]).is_ok());
        assert!(validate_interactive_submission_ids(&[0]).is_err());
        assert!(validate_interactive_submission_ids(&[-1]).is_err());
    }

    struct CheckinEnvGuard {
        previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl CheckinEnvGuard {
        fn clear() -> Self {
            let names = [
                crate::checkin::ENV_BASE_SECONDS,
                crate::checkin::ENV_MIN_SECONDS,
                crate::checkin::ENV_MAX_SECONDS,
                crate::checkin::ENV_BACKOFF_MULTIPLIER,
                crate::checkin::ENV_BACKOFF,
                "SIGNAGE_ALLOW_DEFAULT_PASSWORD",
            ];
            let previous = names
                .iter()
                .copied()
                .map(|name| (name, std::env::var_os(name)))
                .collect::<Vec<_>>();
            for name in names {
                unsafe {
                    std::env::remove_var(name);
                }
            }
            unsafe {
                std::env::set_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD", "1");
            }
            crate::checkin::replace_cached_policy_for_test(
                crate::checkin::CheckinPolicy::from_env(),
            );
            Self { previous }
        }
    }

    impl Drop for CheckinEnvGuard {
        fn drop(&mut self) {
            for (name, value) in &self.previous {
                unsafe {
                    match value {
                        Some(old) => std::env::set_var(name, old),
                        None => std::env::remove_var(name),
                    }
                }
            }
            crate::checkin::replace_cached_policy_for_test(
                crate::checkin::CheckinPolicy::from_env(),
            );
        }
    }

    async fn json_from_handler_response(response: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read handler body");
        serde_json::from_slice(&bytes).expect("handler JSON")
    }

    fn assert_next_checkin_in_bounds(value: &serde_json::Value, base: u64, min: u64, max: u64) {
        let seconds = value
            .as_u64()
            .unwrap_or_else(|| panic!("next_checkin_seconds missing or not u64: {value}"));
        let (low, high) = crate::checkin::jitter_bounds(base, min, max);
        assert!(
            (low..=high).contains(&seconds),
            "next_checkin_seconds {seconds} outside [{low}, {high}] for base {base}"
        );
    }

    async fn register_checkin_client(
        repository: &ClientRepository,
        client_id: &str,
        token: &str,
    ) -> ConnectedClientInfo {
        let payload: ClientRegisterRequest = serde_json::from_value(serde_json::json!({
            "client_id": client_id,
            "hostname": client_id,
            "client_agent": true,
            "client_auth_token": token,
        }))
        .expect("register payload");
        let state = RuntimeState::postgres(repository.postgres_store());
        let value = register_client(State(state), HeaderMap::new(), Uri::from_static("/api/clients/register"), Json(payload))
            .await
            .expect("register")
            .0;
        serde_json::from_value(value).expect("register response")
    }

    #[tokio::test]
    async fn next_checkin_seconds_is_present_and_jittered_on_register_and_config() {
        let _env_lock = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _env = CheckinEnvGuard::clear();
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        let _maint = crate::maintenance::TestGuard::activate();

        let repository = crate::test_db::repo().await;
        let token = "c".repeat(32);
        let client_id = "checkin-jitter-client";
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..24 {
            let info = register_checkin_client(&repository, client_id, &token).await;
            let encoded = serde_json::to_value(&info).expect("serialize register");
            assert_eq!(encoded["sync_interval_seconds"], serde_json::Value::Null);
            assert_next_checkin_in_bounds(&encoded["next_checkin_seconds"], 30, 5, 3600);
            seen.insert(info.next_checkin_seconds);
        }
        assert!(
            seen.len() > 1,
            "register next_checkin_seconds should jitter across responses, got {seen:?}"
        );

        let auth = crate::auth::AuthState::from_env();
        let mut headers = HeaderMap::new();
        headers.insert(
            "X-SCREENTRA-CLIENT-TOKEN",
            token.parse().expect("client token header"),
        );
        for _ in 0..12 {
            let config = json_from_handler_response(
                get_client_config(
                    State(repository.clone()),
                    Extension(auth.clone()),
                    headers.clone(),
                    Path(client_id.to_string()),
                )
                .await
                .expect("client config"),
            )
            .await;
            assert_eq!(config["sync_interval_seconds"], 30);
            assert_next_checkin_in_bounds(&config["next_checkin_seconds"], 30, 5, 3600);

            let display = json_from_handler_response(
                get_client_display_config(
                    State(repository.clone()),
                    Extension(auth.clone()),
                    headers.clone(),
                    Path((client_id.to_string(), 0)),
                )
                .await
                .expect("display config"),
            )
            .await;
            assert_eq!(display["sync_interval_seconds"], 30);
            assert_next_checkin_in_bounds(&display["next_checkin_seconds"], 30, 5, 3600);
        }
    }

    #[tokio::test]
    async fn checkin_policy_honors_env_and_runtime_state_overrides() {
        let _env_lock = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _env = CheckinEnvGuard::clear();
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        let _maint = crate::maintenance::TestGuard::activate();

        unsafe {
            std::env::set_var(crate::checkin::ENV_BASE_SECONDS, "50");
            std::env::set_var(crate::checkin::ENV_MIN_SECONDS, "10");
            std::env::set_var(crate::checkin::ENV_MAX_SECONDS, "80");
        }
        let repository = crate::test_db::repo().await;
        let token = "d".repeat(32);
        let info = register_checkin_client(&repository, "checkin-env-client", &token).await;
        assert_next_checkin_in_bounds(&serde_json::json!(info.next_checkin_seconds), 50, 10, 80);

        let store = crate::state_store::StateStore::new(repository.postgres_store());
        store
            .put_runtime_state(
                crate::checkin::RUNTIME_STATE_KEY,
                r#"{"base_seconds":70,"min_seconds":20,"max_seconds":90}"#,
                &Utc::now().to_rfc3339(),
            )
            .await
            .expect("store checkin policy");
        let overridden = register_checkin_client(&repository, "checkin-env-client", &token).await;
        assert_next_checkin_in_bounds(
            &serde_json::json!(overridden.next_checkin_seconds),
            70,
            20,
            90,
        );

        let auth = crate::auth::AuthState::from_env();
        let mut headers = HeaderMap::new();
        headers.insert(
            "X-SCREENTRA-CLIENT-TOKEN",
            token.parse().expect("client token header"),
        );
        let config = json_from_handler_response(
            get_client_config(
                State(repository.clone()),
                Extension(auth.clone()),
                headers.clone(),
                Path("checkin-env-client".to_string()),
            )
            .await
            .expect("config after runtime override"),
        )
        .await;
        assert_eq!(config["sync_interval_seconds"], 30);
        assert_next_checkin_in_bounds(&config["next_checkin_seconds"], 70, 20, 90);
        let display = json_from_handler_response(
            get_client_display_config(
                State(repository),
                Extension(auth),
                headers,
                Path(("checkin-env-client".to_string(), 0)),
            )
            .await
            .expect("display config after runtime override"),
        )
        .await;
        assert_next_checkin_in_bounds(&display["next_checkin_seconds"], 70, 20, 90);
    }

    #[tokio::test]
    async fn read_only_maintenance_applies_checkin_backoff_multiplier() {
        let _env_lock = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _env = CheckinEnvGuard::clear();
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        let maint = crate::maintenance::TestGuard::activate();

        let repository = crate::test_db::repo().await;
        let token = "e".repeat(32);
        let normal = register_checkin_client(&repository, "checkin-maint-client", &token).await;
        assert_next_checkin_in_bounds(&serde_json::json!(normal.next_checkin_seconds), 30, 5, 3600);

        maint.enable(Some("check-in backoff"));
        let backed_off = register_checkin_client(&repository, "checkin-maint-client", &token).await;
        assert_next_checkin_in_bounds(
            &serde_json::json!(backed_off.next_checkin_seconds),
            60,
            5,
            3600,
        );

        unsafe {
            std::env::set_var(crate::checkin::ENV_BACKOFF_MULTIPLIER, "3");
        }
        let custom = register_checkin_client(&repository, "checkin-maint-client", &token).await;
        assert_next_checkin_in_bounds(&serde_json::json!(custom.next_checkin_seconds), 90, 5, 3600);
    }

    #[tokio::test]
    async fn online_and_stale_thresholds_scale_when_checkin_interval_exceeds_45s() {
        let _env_lock = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _env = CheckinEnvGuard::clear();
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        let _maint = crate::maintenance::TestGuard::activate();

        let repository = crate::test_db::repo().await;
        let seen_100 = (Utc::now() - chrono::Duration::seconds(100)).to_rfc3339();
        repository
            .register_client(
                &ClientRegistration {
                    id: "checkin-threshold-client".into(),
                    name: "Threshold".into(),
                    address: "127.0.0.1".into(),
                    role: "player".into(),
                    version: None,
                    uptime_seconds: None,
                    cpu_usage: None,
                    cpu_temp: None,
                    memory_used: None,
                    memory_total: None,
                    disk_used: None,
                    disk_total: None,
                    active_layout_id: None,
                    last_seen: seen_100.clone(),
                    last_command_result: None,
                    last_command_at: None,
                    installer_detected_max_displays: None,
                    touch_binding: None,
                    theme: None,
                    max_displays: None,
                    client_auth_token_hash: None,
                },
                &[],
            )
            .await
            .expect("seed client");

        crate::checkin::replace_cached_policy_for_test(crate::checkin::CheckinPolicy::from_env());
        assert_eq!(client_status_from_last_seen(&seen_100), "stale");

        unsafe {
            std::env::set_var(crate::checkin::ENV_BASE_SECONDS, "60");
        }
        let listed = connected_clients(
            State(repository.clone()),
            None,
            Query(ClientListQuery::default()),
        )
        .await
        .expect("list clients");
        let client = listed
            .0
            .iter()
            .find(|row| row.id == "checkin-threshold-client")
            .expect("listed client");
        assert_eq!(
            client.status, "online",
            "100s-old heartbeat must stay online when the 60s interval scales the 90s floor"
        );
        assert_eq!(crate::checkin::online_threshold_secs(), 180);
        assert_eq!(crate::checkin::stale_threshold_secs(), 600);

        let seen_200 = (Utc::now() - chrono::Duration::seconds(200)).to_rfc3339();
        assert_eq!(client_status_from_last_seen(&seen_200), "stale");
        let seen_700 = (Utc::now() - chrono::Duration::seconds(700)).to_rfc3339();
        assert_eq!(client_status_from_last_seen(&seen_700), "offline");
        assert_eq!(
            effective_client_display_status(false, true, &seen_200),
            "stale"
        );
    }

    fn sample_layout(id: &str, name: &str) -> Layout {
        Layout {
            id: id.to_string(),
            name: name.to_string(),
            widgets: vec![],
            interactive: false,
            canvas_orientation: "landscape".to_string(),
            folder_id: None,
            page_type: "single".to_string(),
            timing_mode: "global".to_string(),
            duration: 15,
            shuffle: false,
            items: vec![],
            created_at: Utc::now().to_rfc3339(),
            updated_at: Utc::now().to_rfc3339(),
            data_capture: None,
            interactive_theme: None,
            kind: "signage".to_string(),
            publish_at: None,
            expires_at: None,
        }
    }

    async fn handler_json_and_etag(
        response: Response,
    ) -> (StatusCode, Option<String>, serde_json::Value) {
        let status = response.status();
        let etag = response
            .headers()
            .get(axum::http::header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read handler body");
        let json = if bytes.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_slice(&bytes).expect("handler JSON")
        };
        (status, etag, json)
    }

    fn client_headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            "X-SCREENTRA-CLIENT-TOKEN",
            token.parse().expect("client token header"),
        );
        headers
    }

    fn inm_headers(token: Option<&str>, etag: &str) -> HeaderMap {
        let mut headers = token.map(client_headers).unwrap_or_default();
        headers.insert(
            axum::http::header::IF_NONE_MATCH,
            etag.parse().expect("etag header"),
        );
        headers
    }

    #[tokio::test]
    async fn config_and_layout_player_etag_304_even_when_server_time_advances() {
        let _env_lock = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _env = CheckinEnvGuard::clear();
        let _cache_lock = crate::response_cache::TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::response_cache::reset_for_test();

        let repository = crate::test_db::repo().await;
        let token = "f".repeat(32);
        let client_id = "etag-config-client";
        register_checkin_client(&repository, client_id, &token).await;
        let layout = sample_layout("etag-layout-1", "ETag Layout");
        repository.save_layout(&layout).await.expect("save layout");
        repository
            .set_client_assignment(client_id, Some(&layout.id))
            .await
            .expect("assign layout");

        let auth = crate::auth::AuthState::from_env();
        let headers = client_headers(&token);

        let first_config = get_client_config(
            State(repository.clone()),
            Extension(auth.clone()),
            headers.clone(),
            Path(client_id.to_string()),
        )
        .await
        .expect("client config");
        let (status, etag, body) = handler_json_and_etag(first_config).await;
        assert_eq!(status, StatusCode::OK);
        let etag = etag.expect("config ETag");
        assert!(etag.starts_with('"') && etag.len() == 66);
        let first_server_time = body["server_time"].as_str().unwrap().to_string();
        tokio::time::sleep(Duration::from_millis(20)).await;

        let matched = get_client_config(
            State(repository.clone()),
            Extension(auth.clone()),
            inm_headers(Some(&token), &etag),
            Path(client_id.to_string()),
        )
        .await
        .expect("conditional client config");
        let (status, matched_etag, matched_body) = handler_json_and_etag(matched).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
        assert_eq!(matched_etag.as_deref(), Some(etag.as_str()));
        assert!(matched_body.is_null());

        let refreshed = get_client_config(
            State(repository.clone()),
            Extension(auth.clone()),
            headers.clone(),
            Path(client_id.to_string()),
        )
        .await
        .expect("uncached-header client config");
        let (status, refreshed_etag, refreshed_body) = handler_json_and_etag(refreshed).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(refreshed_etag.as_deref(), Some(etag.as_str()));
        assert_ne!(
            refreshed_body["server_time"].as_str().unwrap(),
            first_server_time,
            "200 responses still carry a fresh server_time"
        );

        let first_display = get_client_display_config(
            State(repository.clone()),
            Extension(auth.clone()),
            headers.clone(),
            Path((client_id.to_string(), 0)),
        )
        .await
        .expect("display config");
        let (status, display_etag, _) = handler_json_and_etag(first_display).await;
        assert_eq!(status, StatusCode::OK);
        let display_etag = display_etag.expect("display ETag");
        tokio::time::sleep(Duration::from_millis(20)).await;
        let display_304 = get_client_display_config(
            State(repository.clone()),
            Extension(auth.clone()),
            inm_headers(Some(&token), &format!("W/{display_etag}")),
            Path((client_id.to_string(), 0)),
        )
        .await
        .expect("conditional display config");
        let (status, _, body) = handler_json_and_etag(display_304).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
        assert!(body.is_null());

        let first_layout = get_player_layout(
            State(repository.clone()),
            HeaderMap::new(),
            Path(layout.id.clone()),
        )
        .await
        .expect("player layout");
        let (status, layout_etag, layout_body) = handler_json_and_etag(first_layout).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(layout_body["id"], layout.id);
        let layout_etag = layout_etag.expect("layout ETag");
        let layout_304 = get_player_layout(
            State(repository.clone()),
            inm_headers(None, &format!("\"other\", {layout_etag}")),
            Path(layout.id.clone()),
        )
        .await
        .expect("conditional player layout");
        let (status, _, body) = handler_json_and_etag(layout_304).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
        assert!(body.is_null());

        let star = get_player_layout(State(repository), inm_headers(None, "*"), Path(layout.id))
            .await
            .expect("star player layout");
        assert_eq!(star.status(), StatusCode::NOT_MODIFIED);
        crate::response_cache::reset_for_test();
    }

    #[tokio::test]
    async fn layout_expiry_timestamps_are_validated_normalized_and_cleared() {
        let repository = crate::test_db::repo().await;
        let mut layout = sample_layout("expiry-validate", "Expiry Validate");
        layout.publish_at = Some("2026-12-27T08:00:00-05:00".into());
        layout.expires_at = Some("2026-12-28T00:00:00Z".into());
        let created = create_layout(State(repository.clone()), None, AxumJson(layout))
            .await
            .expect("create layout with window");
        assert_eq!(created.0.publish_at.as_deref(), Some("2026-12-27T13:00:00Z"));
        assert_eq!(created.0.expires_at.as_deref(), Some("2026-12-28T00:00:00Z"));

        let mut invalid = sample_layout("expiry-invalid", "Bad Window");
        invalid.publish_at = Some("not-a-timestamp".into());
        let err = create_layout(State(repository.clone()), None, AxumJson(invalid))
            .await
            .expect_err("invalid timestamp");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);

        let mut inverted = sample_layout("expiry-inverted", "Inverted");
        inverted.publish_at = Some("2026-12-28T00:00:00Z".into());
        inverted.expires_at = Some("2026-12-27T00:00:00Z".into());
        let err = create_layout(State(repository.clone()), None, AxumJson(inverted))
            .await
            .expect_err("inverted window");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);

        let omitted = serde_json::json!({
            "id": "expiry-validate",
            "name": "Expiry Validate",
            "widgets": [],
            "kind": "signage",
            "page_type": "single",
            "timing_mode": "global",
            "canvas_orientation": "landscape"
        });
        let preserved = update_layout(
            State(repository.clone()),
            None,
            Path("expiry-validate".into()),
            axum::body::Bytes::from(serde_json::to_vec(&omitted).unwrap()),
        )
        .await
        .expect("omitted expiry fields stay");
        assert_eq!(preserved.0.publish_at.as_deref(), Some("2026-12-27T13:00:00Z"));

        let cleared = serde_json::json!({
            "id": "expiry-validate",
            "name": "Expiry Validate",
            "widgets": [],
            "kind": "signage",
            "page_type": "single",
            "timing_mode": "global",
            "canvas_orientation": "landscape",
            "publish_at": "",
            "expires_at": null
        });
        let cleared = update_layout(
            State(repository),
            None,
            Path("expiry-validate".into()),
            axum::body::Bytes::from(serde_json::to_vec(&cleared).unwrap()),
        )
        .await
        .expect("clear expiry");
        assert!(cleared.0.publish_at.is_none());
        assert!(cleared.0.expires_at.is_none());
    }

    #[tokio::test]
    async fn player_config_filters_set_entries_falls_back_and_sets_next_change_at() {
        let _env_lock = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _env = CheckinEnvGuard::clear();
        let _cache_lock = crate::response_cache::TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::response_cache::reset_for_test();

        let repository = crate::test_db::repo().await;
        let token = "e".repeat(32);
        let client_id = "expiry-player";
        register_checkin_client(&repository, client_id, &token).await;

        let mut default_layout = sample_layout("expiry-default", "Default");
        let mut assigned = sample_layout("expiry-assigned", "Assigned");
        assigned.expires_at = Some((Utc::now() - chrono::Duration::minutes(1)).to_rfc3339());
        let mut future_slide = sample_layout("expiry-future-slide", "Future Slide");
        future_slide.publish_at = Some((Utc::now() + chrono::Duration::hours(3)).to_rfc3339());
        let live_slide = sample_layout("expiry-live-slide", "Live Slide");
        default_layout.expires_at = Some((Utc::now() + chrono::Duration::hours(6)).to_rfc3339());
        for layout in [&default_layout, &assigned, &future_slide, &live_slide] {
            repository.save_layout(layout).await.expect("save layout");
        }
        repository
            .set_client_assignment(client_id, Some(&default_layout.id))
            .await
            .expect("default assignment");
        repository
            .set_display_layout(client_id, 0, Some(&assigned.id))
            .await
            .expect("display assignment");

        let set = LayoutSetWithItems {
            id: "expiry-set".into(),
            name: "Expiry set".into(),
            shuffle: false,
            dwell_secs: 15,
            items: vec![
                LayoutSetEntry {
                    id: "expiry-set-default".into(),
                    layout_set_id: "expiry-set".into(),
                    layout_id: default_layout.id.clone(),
                    position: 0,
                    interval_secs: Some(15),
                    transition: None,
                    publish_at: None,
                    expires_at: None,
                },
                LayoutSetEntry {
                    id: "expiry-set-live".into(),
                    layout_set_id: "expiry-set".into(),
                    layout_id: live_slide.id.clone(),
                    position: 1,
                    interval_secs: Some(15),
                    transition: None,
                    publish_at: None,
                    expires_at: None,
                },
                LayoutSetEntry {
                    id: "expiry-set-future".into(),
                    layout_set_id: "expiry-set".into(),
                    layout_id: future_slide.id.clone(),
                    position: 2,
                    interval_secs: Some(15),
                    transition: None,
                    publish_at: Some((Utc::now() + chrono::Duration::hours(2)).to_rfc3339()),
                    expires_at: None,
                },
            ],
            created_at: Utc::now().to_rfc3339(),
            updated_at: Utc::now().to_rfc3339(),
        };
        repository.create_layout_set(&set).await.expect("create set");

        let auth = crate::auth::AuthState::from_env();
        let response = get_client_display_config(
            State(repository.clone()),
            Extension(auth.clone()),
            client_headers(&token),
            Path((client_id.to_string(), 0)),
        )
        .await
        .expect("display config");
        let (status, etag, body) = handler_json_and_etag(response).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["assigned_layout_id"], default_layout.id);
        let next_change = body["next_change_at"].as_str().expect("next_change_at");
        assert!(crate::content_expiry::parse_timestamp_utc(next_change).unwrap() > Utc::now());
        if let Some(items) = body.pointer("/layout_set/items").and_then(|value| value.as_array()) {
            let ids: Vec<_> = items.iter().filter_map(|item| item["layout_id"].as_str()).collect();
            assert!(ids.contains(&live_slide.id.as_str()) || ids.contains(&default_layout.id.as_str()));
            assert!(!ids.contains(&future_slide.id.as_str()));
        }

        crate::response_cache::set_ttl_for_test(Duration::from_secs(30));
        let etag = etag.expect("etag");
        let matched = get_client_display_config(
            State(repository.clone()),
            Extension(auth.clone()),
            inm_headers(Some(&token), &etag),
            Path((client_id.to_string(), 0)),
        )
        .await
        .expect("cached config");
        assert_eq!(matched.status(), StatusCode::NOT_MODIFIED);

        let mut soon = default_layout.clone();
        soon.expires_at = Some((Utc::now() + chrono::Duration::seconds(1)).to_rfc3339());
        repository.save_layout(&soon).await.expect("short expiry");
        crate::response_cache::invalidate_all();
        let first = get_client_display_config(
            State(repository.clone()),
            Extension(auth.clone()),
            client_headers(&token),
            Path((client_id.to_string(), 0)),
        )
        .await
        .expect("config before expiry");
        let (_, first_etag, first_body) = handler_json_and_etag(first).await;
        assert_eq!(first_body["assigned_layout_id"], default_layout.id);
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let after = get_client_display_config(
            State(repository),
            Extension(auth),
            inm_headers(Some(&token), first_etag.as_deref().unwrap_or("")),
            Path((client_id.to_string(), 0)),
        )
        .await
        .expect("config after next_change_at");
        assert_ne!(after.status(), StatusCode::NOT_MODIFIED);
        let (_, _, after_body) = handler_json_and_etag(after).await;
        assert_ne!(after_body["assigned_layout_id"], default_layout.id);
        crate::response_cache::reset_for_test();
    }

    #[tokio::test]
    async fn response_cache_invalidation_and_ttl_refresh_layout_and_assignment() {
        let _env_lock = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _env = CheckinEnvGuard::clear();
        let _cache_lock = crate::response_cache::TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::response_cache::reset_for_test();

        let repository = crate::test_db::repo().await;
        let token = "g".repeat(32);
        let client_id = "etag-invalidate-client";
        register_checkin_client(&repository, client_id, &token).await;
        let layout = sample_layout("etag-layout-2", "Original");
        repository.save_layout(&layout).await.expect("save layout");
        repository
            .set_client_assignment(client_id, Some(&layout.id))
            .await
            .expect("assign layout");

        let auth = crate::auth::AuthState::from_env();
        let headers = client_headers(&token);
        let first = get_client_display_config(
            State(repository.clone()),
            Extension(auth.clone()),
            headers.clone(),
            Path((client_id.to_string(), 0)),
        )
        .await
        .expect("display config");
        let (_, etag, body) = handler_json_and_etag(first).await;
        let etag = etag.expect("etag");
        assert_eq!(body["layout"]["name"], "Original");

        repository
            .set_client_assignment(client_id, None)
            .await
            .expect("unassign in database");
        let stale = get_client_display_config(
            State(repository.clone()),
            Extension(auth.clone()),
            headers.clone(),
            Path((client_id.to_string(), 0)),
        )
        .await
        .expect("cached display config");
        let (_, _, stale_body) = handler_json_and_etag(stale).await;
        assert_eq!(
            stale_body["assigned_layout_id"], layout.id,
            "cache hit must serve the cached assignment without rebuilding from Postgres"
        );

        crate::response_cache::invalidate_client(client_id);
        let after_assignment = get_client_display_config(
            State(repository.clone()),
            Extension(auth.clone()),
            inm_headers(Some(&token), &etag),
            Path((client_id.to_string(), 0)),
        )
        .await
        .expect("display config after assignment invalidation");
        let (status, new_etag, body) = handler_json_and_etag(after_assignment).await;
        assert_eq!(status, StatusCode::OK);
        assert_ne!(new_etag.as_deref(), Some(etag.as_str()));
        assert!(body["assigned_layout_id"].is_null());

        repository
            .set_client_assignment(client_id, Some(&layout.id))
            .await
            .expect("reassign");
        crate::response_cache::invalidate_client(client_id);
        let assigned = get_client_display_config(
            State(repository.clone()),
            Extension(auth.clone()),
            headers.clone(),
            Path((client_id.to_string(), 0)),
        )
        .await
        .expect("reassigned display config");
        let (_, assigned_etag, _) = handler_json_and_etag(assigned).await;
        let assigned_etag = assigned_etag.expect("assigned etag");

        let mut published = layout.clone();
        published.name = "Published".to_string();
        repository
            .save_layout(&published)
            .await
            .expect("save published layout");
        publish_snapshot(
            &repository,
            &published.id,
            &published,
            Some("tester"),
            None,
            None,
        )
        .await
        .expect("publish");
        let after_publish = get_client_display_config(
            State(repository.clone()),
            Extension(auth.clone()),
            inm_headers(Some(&token), &assigned_etag),
            Path((client_id.to_string(), 0)),
        )
        .await
        .expect("display config after publish");
        let (status, _, body) = handler_json_and_etag(after_publish).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["layout"]["name"], "Published");

        let player = get_player_layout(
            State(repository.clone()),
            HeaderMap::new(),
            Path(published.id.clone()),
        )
        .await
        .expect("player layout after publish");
        let (_, player_etag, player_body) = handler_json_and_etag(player).await;
        assert_eq!(player_body["name"], "Published");
        let player_etag = player_etag.expect("player etag");

        let mut renamed = published.clone();
        renamed.name = "Edited".to_string();
        repository.save_layout(&renamed).await.expect("edit layout");
        crate::response_cache::invalidate_layout(&renamed.id);
        let after_edit = get_player_layout(
            State(repository.clone()),
            inm_headers(None, &player_etag),
            Path(renamed.id.clone()),
        )
        .await
        .expect("player layout after edit");
        let (status, _, body) = handler_json_and_etag(after_edit).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["name"], "Edited");

        crate::response_cache::set_ttl_for_test(Duration::from_millis(40));
        let primed = get_player_layout(
            State(repository.clone()),
            HeaderMap::new(),
            Path(renamed.id.clone()),
        )
        .await
        .expect("prime layout cache");
        let (_, ttl_etag, _) = handler_json_and_etag(primed).await;
        let ttl_etag = ttl_etag.expect("ttl etag");
        let mut expired_edit = renamed.clone();
        expired_edit.name = "After TTL".to_string();
        repository
            .save_layout(&expired_edit)
            .await
            .expect("edit without invalidation");
        tokio::time::sleep(Duration::from_millis(60)).await;
        let after_ttl = get_player_layout(
            State(repository),
            inm_headers(None, &ttl_etag),
            Path(expired_edit.id),
        )
        .await
        .expect("player layout after ttl");
        let (status, _, body) = handler_json_and_etag(after_ttl).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["name"], "After TTL");
        crate::response_cache::reset_for_test();
    }

    fn command_admin() -> crate::middleware::AuthenticatedPrincipal {
        crate::middleware::AuthenticatedPrincipal {
            username: "fleet-admin".to_string(),
            role: "admin".to_string(),
        }
    }

    fn command_operator() -> crate::middleware::AuthenticatedPrincipal {
        crate::middleware::AuthenticatedPrincipal {
            username: "fleet-operator".to_string(),
            role: "operator".to_string(),
        }
    }

    async fn register_command_client(repository: &ClientRepository, client_id: &str, token: &str) {
        register_checkin_client(repository, client_id, token).await;
    }

    async fn register_command_client_version(
        repository: &ClientRepository,
        client_id: &str,
        token: &str,
        version: &str,
    ) {
        let payload: ClientRegisterRequest = serde_json::from_value(serde_json::json!({
            "client_id": client_id,
            "hostname": client_id,
            "client_agent": true,
            "client_auth_token": token,
            "version": version,
        }))
        .expect("register payload with version");
        let state = RuntimeState::postgres(repository.postgres_store());
        let _ = register_client(
            State(state),
            HeaderMap::new(),
            Uri::from_static("/api/clients/register"),
            Json(payload),
        )
        .await
        .expect("register with version");
    }

    fn command_token_headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            "X-SCREENTRA-CLIENT-TOKEN",
            token.parse().expect("client token header"),
        );
        headers
    }

    #[test]
    fn pending_command_identity_support_follows_client_version() {
        for version in [
            None,
            Some(""),
            Some("unknown"),
            Some("0.1.20"),
            Some("v0.1.20"),
            Some("0.1.21-rc.1"),
            Some("0.1.22-rc.2"),
            Some("0.1.22-rc.23"),
            Some("0.1.22-rc.24"),
        ] {
            assert!(
                !client_supports_pending_command_identity(version),
                "expected legacy version {version:?}"
            );
        }
        for version in [
            "0.1.22-rc.25",
            "v0.1.22-rc.25",
            "0.1.22-rc.26",
            "0.1.22",
            "v0.1.22",
            "0.1.23-rc.1",
            "0.1.23",
            "0.2.0",
        ] {
            assert!(
                client_supports_pending_command_identity(Some(version)),
                "expected modern version {version}"
            );
        }
    }

    #[test]
    fn client_command_ttl_defaults_and_bounds() {
        assert_eq!(resolve_client_command_ttl("reload_layout", None).unwrap(), 180);
        assert_eq!(
            resolve_client_command_ttl("update_client", None).unwrap(),
            7 * 24 * 3600
        );
        assert_eq!(resolve_client_command_ttl("reload_layout", Some(3600)).unwrap(), 3600);
        assert!(resolve_client_command_ttl("reload_layout", Some(0)).is_err());
        assert!(resolve_client_command_ttl("reload_layout", Some(7 * 24 * 3600 + 1)).is_err());
    }

    #[tokio::test]
    async fn client_command_history_queues_fifo_correlates_results_and_cancels() {
        let repository = crate::test_db::repo().await;
        let token = "e".repeat(32);
        let client_id = "command-history-client";
        register_command_client(&repository, client_id, &token).await;

        let first = set_client_command(
            State(repository.clone()),
            Extension(command_admin()),
            Path(client_id.to_string()),
            Json(CommandRequest {
                action: "reload_layout".into(),
                payload: None,
                ttl_seconds: Some(600),
                _requested_by: None,
            }),
        )
        .await
        .expect("queue first")
        .0;
        let second = set_client_command(
            State(repository.clone()),
            Extension(command_admin()),
            Path(client_id.to_string()),
            Json(CommandRequest {
                action: "refresh_cache".into(),
                payload: None,
                ttl_seconds: Some(600),
                _requested_by: None,
            }),
        )
        .await
        .expect("queue second")
        .0;
        assert!(first.command_id.is_some());
        assert_ne!(first.command_id, second.command_id);

        let history = list_client_commands(
            State(repository.clone()),
            Path(client_id.to_string()),
            Query(ClientCommandHistoryQuery { limit: Some(10) }),
        )
        .await
        .expect("history")
        .0;
        assert_eq!(history["count"], 2);
        assert_eq!(history["commands"][0]["action"], "refresh_cache");
        assert_eq!(history["commands"][1]["action"], "reload_layout");
        assert_eq!(history["commands"][1]["status"], "queued");
        assert_eq!(history["commands"][1]["requested_by"], "fleet-admin");

        let delivered = get_client_command(
            State(repository.clone()),
            Path(client_id.to_string()),
            command_token_headers(&token),
        )
        .await
        .expect("poll")
        .0
        .expect("first command");
        assert_eq!(delivered.action, "reload_layout");
        assert_eq!(delivered.command_id, first.command_id);

        let _ = acknowledge_client_command(
            State(repository.clone()),
            Path(client_id.to_string()),
            command_token_headers(&token),
        )
        .await
        .expect("ack first");

        let payload: ClientRegisterRequest = serde_json::from_value(serde_json::json!({
            "client_id": client_id,
            "hostname": client_id,
            "client_agent": true,
            "client_auth_token": token,
            "last_command_result": {
                "action": "reload_layout",
                "ok": true,
                "command_id": first.command_id,
                "finished_at": Utc::now().to_rfc3339(),
                "message": "reloaded"
            }
        }))
        .expect("result payload");
        let state = RuntimeState::postgres(repository.postgres_store());
        let _ = register_client(
            State(state),
            HeaderMap::new(),
            Uri::from_static("/api/clients/register"),
            Json(payload),
        )
        .await
        .expect("report result");

        let after_result = list_client_commands(
            State(repository.clone()),
            Path(client_id.to_string()),
            Query(ClientCommandHistoryQuery { limit: Some(10) }),
        )
        .await
        .expect("history after result")
        .0;
        let first_row = after_result["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == first.command_id.clone().unwrap())
            .expect("first history row");
        assert_eq!(first_row["status"], "succeeded");
        assert_eq!(first_row["result"]["ok"], true);

        let delivered_second = get_client_command(
            State(repository.clone()),
            Path(client_id.to_string()),
            command_token_headers(&token),
        )
        .await
        .expect("poll second")
        .0
        .expect("second command");
        assert_eq!(delivered_second.action, "refresh_cache");
        let _ = acknowledge_client_command(
            State(repository.clone()),
            Path(client_id.to_string()),
            command_token_headers(&token),
        )
        .await
        .expect("ack second");

        let legacy_payload: ClientRegisterRequest = serde_json::from_value(serde_json::json!({
            "client_id": client_id,
            "hostname": client_id,
            "client_agent": true,
            "client_auth_token": token,
            "last_command_result": {
                "action": "refresh_cache",
                "ok": false,
                "finished_at": Utc::now().to_rfc3339(),
                "message": "legacy client omitted command_id"
            }
        }))
        .expect("legacy result payload");
        let state = RuntimeState::postgres(repository.postgres_store());
        let _ = register_client(
            State(state),
            HeaderMap::new(),
            Uri::from_static("/api/clients/register"),
            Json(legacy_payload),
        )
        .await
        .expect("legacy result");
        let after_legacy = list_client_commands(
            State(repository.clone()),
            Path(client_id.to_string()),
            Query(ClientCommandHistoryQuery { limit: Some(10) }),
        )
        .await
        .expect("history after legacy")
        .0;
        let second_row = after_legacy["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == second.command_id.clone().unwrap())
            .expect("second history row");
        assert_eq!(second_row["status"], "failed");

        let queued = set_client_command(
            State(repository.clone()),
            Extension(command_admin()),
            Path(client_id.to_string()),
            Json(CommandRequest {
                action: "restart_renderer".into(),
                payload: None,
                ttl_seconds: Some(600),
                _requested_by: None,
            }),
        )
        .await
        .expect("queue cancel target")
        .0;
        let cancelled = cancel_client_command(
            State(repository.clone()),
            Extension(command_admin()),
            Path((client_id.to_string(), queued.command_id.clone().unwrap())),
        )
        .await
        .expect("cancel queued")
        .0;
        assert_eq!(cancelled["cancelled"], true);

        let forbidden = cancel_client_command(
            State(repository.clone()),
            Extension(command_operator()),
            Path((client_id.to_string(), queued.command_id.clone().unwrap())),
        )
        .await
        .expect_err("operator cannot cancel");
        assert_eq!(forbidden.0, StatusCode::FORBIDDEN);

        let queued_ro = set_client_command(
            State(repository.clone()),
            Extension(command_admin()),
            Path(client_id.to_string()),
            Json(CommandRequest {
                action: "restart_kiosk".into(),
                payload: None,
                ttl_seconds: Some(600),
                _requested_by: None,
            }),
        )
        .await
        .expect("queue read-only cancel target")
        .0;
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        let maint = crate::maintenance::TestGuard::activate();
        maint.enable(Some("command cancel"));
        let blocked = cancel_client_command(
            State(repository),
            Extension(command_admin()),
            Path((client_id.to_string(), queued_ro.command_id.unwrap())),
        )
        .await
        .expect_err("read-only blocks cancel");
        assert_eq!(blocked.0, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn longer_lived_update_client_survives_legacy_ttl_and_expires_after_deadline() {
        let repository = crate::test_db::repo().await;
        let token = "f".repeat(32);
        let client_id = "command-ttl-client";
        register_command_client(&repository, client_id, &token).await;
        let queued = set_client_command(
            State(repository.clone()),
            Extension(command_admin()),
            Path(client_id.to_string()),
            Json(CommandRequest {
                action: "update_client".into(),
                payload: None,
                ttl_seconds: None,
                _requested_by: None,
            }),
        )
        .await
        .expect("queue update")
        .0;
        let expires = chrono::DateTime::parse_from_rfc3339(queued.expires_at.as_deref().unwrap())
            .unwrap()
            .with_timezone(&Utc);
        let requested = chrono::DateTime::parse_from_rfc3339(&queued.requested_at)
            .unwrap()
            .with_timezone(&Utc);
        assert!(expires.signed_duration_since(requested).num_seconds() > 180);

        repository
            .postgres_store()
            .client_for_tests()
            .await
            .execute(
                "UPDATE client_command_log SET expires_at=$2 WHERE id=$1",
                &[&queued.command_id.clone().unwrap(), &"2020-01-01T00:00:00Z"],
            )
            .await
            .expect("force expiry");
        let delivered = get_client_command(
            State(repository.clone()),
            Path(client_id.to_string()),
            command_token_headers(&token),
        )
        .await
        .expect("poll expired")
        .0;
        assert!(delivered.is_none());
        let history = list_client_commands(
            State(repository),
            Path(client_id.to_string()),
            Query(ClientCommandHistoryQuery { limit: Some(5) }),
        )
        .await
        .expect("expired history")
        .0;
        assert_eq!(history["commands"][0]["status"], "expired");
    }

    #[tokio::test]
    async fn legacy_update_client_omits_command_identity_and_still_finishes_history() {
        let repository = crate::test_db::repo().await;
        let token = "a".repeat(32);
        let client_id = "legacy-update-client";
        register_command_client_version(&repository, client_id, &token, "0.1.22-rc.23").await;

        let queued = set_client_command(
            State(repository.clone()),
            Extension(command_admin()),
            Path(client_id.to_string()),
            Json(CommandRequest {
                action: "update_client".into(),
                payload: None,
                ttl_seconds: None,
                _requested_by: None,
            }),
        )
        .await
        .expect("queue update")
        .0;
        assert!(queued.command_id.is_some());

        let delivered = get_client_command(
            State(repository.clone()),
            Path(client_id.to_string()),
            command_token_headers(&token),
        )
        .await
        .expect("poll")
        .0
        .expect("update command");
        assert_eq!(delivered.action, "update_client");
        let encoded = serde_json::to_value(&delivered).expect("serialize pending command");
        assert!(encoded.get("command_id").is_none());
        assert!(encoded.get("expires_at").is_none());
        assert_eq!(encoded["action"], "update_client");

        let _ = acknowledge_client_command(
            State(repository.clone()),
            Path(client_id.to_string()),
            command_token_headers(&token),
        )
        .await
        .expect("ack update");

        let payload: ClientRegisterRequest = serde_json::from_value(serde_json::json!({
            "client_id": client_id,
            "hostname": client_id,
            "client_agent": true,
            "client_auth_token": token,
            "version": "0.1.22-rc.23",
            "last_command_result": {
                "action": "update_client",
                "ok": true,
                "finished_at": Utc::now().to_rfc3339(),
                "message": "legacy client omitted command_id"
            }
        }))
        .expect("legacy result payload");
        let state = RuntimeState::postgres(repository.postgres_store());
        let _ = register_client(
            State(state),
            HeaderMap::new(),
            Uri::from_static("/api/clients/register"),
            Json(payload),
        )
        .await
        .expect("legacy result");

        let history = list_client_commands(
            State(repository),
            Path(client_id.to_string()),
            Query(ClientCommandHistoryQuery { limit: Some(5) }),
        )
        .await
        .expect("history after legacy result")
        .0;
        let row = history["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == queued.command_id.clone().unwrap())
            .expect("update history row");
        assert_eq!(row["status"], "succeeded");
        assert_eq!(row["result"]["ok"], true);
    }

    #[tokio::test]
    async fn modern_update_client_keeps_command_identity_fields() {
        for (client_id, version, token_byte) in [
            ("modern-rc25-update-client", "0.1.22-rc.25", "b"),
            ("modern-stable-update-client", "0.1.22", "c"),
        ] {
            let repository = crate::test_db::repo().await;
            let token = token_byte.repeat(32);
            register_command_client_version(&repository, client_id, &token, version).await;
            let queued = set_client_command(
                State(repository.clone()),
                Extension(command_admin()),
                Path(client_id.to_string()),
                Json(CommandRequest {
                    action: "update_client".into(),
                    payload: None,
                    ttl_seconds: None,
                    _requested_by: None,
                }),
            )
            .await
            .expect("queue update")
            .0;
            let delivered = get_client_command(
                State(repository),
                Path(client_id.to_string()),
                command_token_headers(&token),
            )
            .await
            .expect("poll")
            .0
            .expect("update command");
            let encoded = serde_json::to_value(&delivered).expect("serialize pending command");
            assert_eq!(encoded["command_id"], queued.command_id.clone().unwrap());
            assert_eq!(encoded["expires_at"], queued.expires_at.clone().unwrap());
        }
    }

    #[tokio::test]
    async fn legacy_non_update_command_keeps_command_identity_fields() {
        let repository = crate::test_db::repo().await;
        let token = "d".repeat(32);
        let client_id = "legacy-reload-client";
        register_command_client_version(&repository, client_id, &token, "0.1.22-rc.23").await;
        let queued = set_client_command(
            State(repository.clone()),
            Extension(command_admin()),
            Path(client_id.to_string()),
            Json(CommandRequest {
                action: "reload_layout".into(),
                payload: None,
                ttl_seconds: Some(600),
                _requested_by: None,
            }),
        )
        .await
        .expect("queue reload")
        .0;
        let delivered = get_client_command(
            State(repository),
            Path(client_id.to_string()),
            command_token_headers(&token),
        )
        .await
        .expect("poll")
        .0
        .expect("reload command");
        let encoded = serde_json::to_value(&delivered).expect("serialize pending command");
        assert_eq!(encoded["action"], "reload_layout");
        assert_eq!(encoded["command_id"], queued.command_id.clone().unwrap());
        assert_eq!(encoded["expires_at"], queued.expires_at.clone().unwrap());
    }

    async fn register_watchdog_client(
        repository: &ClientRepository,
        client_id: &str,
        token: &str,
        watchdog: Option<serde_json::Value>,
    ) {
        let mut payload = serde_json::json!({
            "client_id": client_id,
            "hostname": client_id,
            "client_agent": true,
            "client_auth_token": token,
            "displays": [{
                "display_index": 0,
                "connector": "HDMI-A-1",
                "label": "Main",
                "width": 1920,
                "height": 1080,
                "enabled": true
            }]
        });
        if let Some(watchdog) = watchdog {
            payload
                .as_object_mut()
                .unwrap()
                .insert("watchdog".to_string(), watchdog);
        }
        let parsed: ClientRegisterRequest =
            serde_json::from_value(payload).expect("register payload");
        let state = RuntimeState::postgres(repository.postgres_store());
        let _ = register_client(
            State(state),
            HeaderMap::new(),
            Uri::from_static("/api/clients/register"),
            Json(parsed),
        )
        .await
        .expect("register");
    }

    #[tokio::test]
    async fn register_persists_watchdog_health_and_ignores_invalid_entries() {
        let _env_lock = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _env = CheckinEnvGuard::clear();
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        let _maint = crate::maintenance::TestGuard::activate();
        let _buffer = crate::heartbeat_buffer::TEST_LOCK.lock().await;

        let repository = crate::test_db::repo().await;
        let token = "w".repeat(32);
        let client_id = "watchdog-health-client";
        register_watchdog_client(&repository, client_id, &token, None).await;
        let (_, _, displays) = repository
            .list_client_displays(client_id)
            .await
            .expect("legacy displays");
        assert_eq!(displays.len(), 1);
        assert!(displays[0].health.is_none());
        assert!(!displays[0].watchdog_static);

        register_watchdog_client(
            &repository,
            client_id,
            &token,
            Some(serde_json::json!({
                "displays": [
                    {
                        "display": 0,
                        "health": "blank",
                        "since": "2026-12-27T06:00:00Z",
                        "last_recovery_at": "2026-12-27T06:03:00Z",
                        "recoveries_last_hour": 1,
                        "reason": "near-uniform frame"
                    },
                    { "display": 0, "health": "sparkling" }
                ],
                "updated_at": "2026-12-27T06:03:00Z"
            })),
        )
        .await;
        let listed = list_client_displays(
            State(repository.clone()),
            Extension(crate::auth::AuthState::from_env()),
            {
                let mut headers = HeaderMap::new();
                headers.insert(
                    "X-SCREENTRA-CLIENT-TOKEN",
                    token.parse().expect("token header"),
                );
                headers
            },
            Path(client_id.to_string()),
        )
        .await
        .expect("list displays")
        .0;
        assert_eq!(listed[0].health.as_deref(), Some("blank"));
        assert_eq!(listed[0].health_since.as_deref(), Some("2026-12-27T06:00:00Z"));
        assert_eq!(
            listed[0].watchdog_last_recovery.as_deref(),
            Some("2026-12-27T06:03:00Z")
        );
        assert_eq!(listed[0].watchdog_reason.as_deref(), Some("near-uniform frame"));
        assert!(!listed[0].watchdog_static);

        repository
            .set_display_watchdog_static(client_id, 0, true)
            .await
            .expect("set static");
        register_watchdog_client(
            &repository,
            client_id,
            &token,
            Some(serde_json::json!({
                "displays": [{
                    "display": 0,
                    "health": "ok",
                    "since": null,
                    "last_recovery_at": "2026-12-27T06:03:00Z"
                }],
                "updated_at": "2026-12-27T06:04:00Z"
            })),
        )
        .await;
        let (_, _, displays) = repository
            .list_client_displays(client_id)
            .await
            .expect("after ok");
        assert_eq!(displays[0].health.as_deref(), Some("ok"));
        assert!(displays[0].watchdog_static, "heartbeats must not clear watchdog_static");
    }

    #[tokio::test]
    async fn player_config_sets_dynamic_and_watchdog_static_hints() {
        let _env_lock = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _cache_lock = crate::response_cache::TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::response_cache::reset_for_test();
        let _env = CheckinEnvGuard::clear();
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        let _maint = crate::maintenance::TestGuard::activate();
        let _buffer = crate::heartbeat_buffer::TEST_LOCK.lock().await;

        let repository = crate::test_db::repo().await;
        let token = "d".repeat(32);
        let client_id = "watchdog-dynamic-client";
        register_watchdog_client(&repository, client_id, &token, None).await;

        let mut static_layout = sample_layout("watchdog-static-layout", "Static");
        static_layout.widgets = vec![Widget {
            id: "text-1".into(),
            widget_type: WidgetType::Text,
            x: 0.0,
            y: 0.0,
            w: 50.0,
            h: 20.0,
            z: 0,
            props: serde_json::json!({"text": "Lobby"}),
        }];
        let mut video_layout = sample_layout("watchdog-video-layout", "Video");
        video_layout.widgets = vec![Widget {
            id: "video-1".into(),
            widget_type: WidgetType::Video,
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 100.0,
            z: 0,
            props: serde_json::json!({"url": "/uploads/videos/clip.mp4"}),
        }];
        let mut slide_a = sample_layout("watchdog-slide-a", "Slide A");
        slide_a.widgets = vec![Widget {
            id: "slide-a-text".into(),
            widget_type: WidgetType::Text,
            x: 0.0,
            y: 0.0,
            w: 50.0,
            h: 20.0,
            z: 0,
            props: serde_json::json!({"text": "A"}),
        }];
        let mut slide_b = sample_layout("watchdog-slide-b", "Slide B");
        slide_b.widgets = vec![Widget {
            id: "slide-b-text".into(),
            widget_type: WidgetType::Text,
            x: 0.0,
            y: 0.0,
            w: 50.0,
            h: 20.0,
            z: 0,
            props: serde_json::json!({"text": "B"}),
        }];
        for layout in [&static_layout, &video_layout, &slide_a, &slide_b] {
            repository.save_layout(layout).await.expect("save layout");
        }
        repository
            .set_display_layout(client_id, 0, Some(&static_layout.id))
            .await
            .expect("assign static");

        let auth = crate::auth::AuthState::from_env();
        let headers = client_headers(&token);
        let static_config = json_from_handler_response(
            get_client_display_config(
                State(repository.clone()),
                Extension(auth.clone()),
                headers.clone(),
                Path((client_id.to_string(), 0)),
            )
            .await
            .expect("static config"),
        )
        .await;
        assert_eq!(static_config["dynamic"], false);
        assert_eq!(static_config["watchdog_static"], false);

        repository
            .set_display_layout(client_id, 0, Some(&video_layout.id))
            .await
            .expect("assign video");
        crate::response_cache::reset_for_test();
        let video_config = json_from_handler_response(
            get_client_display_config(
                State(repository.clone()),
                Extension(auth.clone()),
                headers.clone(),
                Path((client_id.to_string(), 0)),
            )
            .await
            .expect("video config"),
        )
        .await;
        assert_eq!(video_config["dynamic"], true);

        let set = LayoutSetWithItems {
            id: "watchdog-set".into(),
            name: "Watchdog set".into(),
            shuffle: false,
            dwell_secs: 15,
            items: vec![
                LayoutSetEntry {
                    id: "watchdog-set-a".into(),
                    layout_set_id: "watchdog-set".into(),
                    layout_id: slide_a.id.clone(),
                    position: 0,
                    interval_secs: Some(15),
                    transition: None,
                    publish_at: None,
                    expires_at: None,
                },
                LayoutSetEntry {
                    id: "watchdog-set-b".into(),
                    layout_set_id: "watchdog-set".into(),
                    layout_id: slide_b.id.clone(),
                    position: 1,
                    interval_secs: Some(15),
                    transition: None,
                    publish_at: None,
                    expires_at: None,
                },
            ],
            created_at: Utc::now().to_rfc3339(),
            updated_at: Utc::now().to_rfc3339(),
        };
        repository.create_layout_set(&set).await.expect("create set");
        repository
            .set_display_layout(client_id, 0, Some(&slide_a.id))
            .await
            .expect("assign set page");
        crate::response_cache::reset_for_test();
        let set_config = json_from_handler_response(
            get_client_display_config(
                State(repository.clone()),
                Extension(auth.clone()),
                headers.clone(),
                Path((client_id.to_string(), 0)),
            )
            .await
            .expect("set config"),
        )
        .await;
        assert_eq!(set_config["dynamic"], true);

        let first = get_client_display_config(
            State(repository.clone()),
            Extension(auth.clone()),
            headers.clone(),
            Path((client_id.to_string(), 0)),
        )
        .await
        .expect("cached config");
        let (_, etag, _) = handler_json_and_etag(first).await;
        let etag = etag.expect("etag");

        let toggled = set_client_display_watchdog_static(
            State(repository.clone()),
            Extension(command_admin()),
            Path((client_id.to_string(), 0)),
            Json(DisplayWatchdogStaticRequest {
                watchdog_static: true,
            }),
        )
        .await
        .expect("toggle static")
        .0;
        assert_eq!(toggled["watchdog_static"], true);

        let after = get_client_display_config(
            State(repository.clone()),
            Extension(auth.clone()),
            inm_headers(Some(&token), &etag),
            Path((client_id.to_string(), 0)),
        )
        .await
        .expect("config after toggle");
        let (status, new_etag, body) = handler_json_and_etag(after).await;
        assert_eq!(status, StatusCode::OK);
        assert_ne!(new_etag.as_deref(), Some(etag.as_str()));
        assert_eq!(body["watchdog_static"], true);
        crate::response_cache::reset_for_test();
    }

    fn gzip_diagnostics_bytes(payload: &[u8]) -> Vec<u8> {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::io::Write;
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(payload).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn sanitized_command_result_keeps_diagnostics_bundle_fields() {
        let sanitized = sanitized_command_result(&serde_json::json!({
            "action": "pull_logs",
            "ok": true,
            "message": "uploaded",
            "bundle_id": "bundle-1",
            "size_bytes": 1234,
            "redaction_count": 4,
            "included_sources": ["heartbeat-journal", "actor-journal"],
            "warnings": ["kiosk-log unavailable"],
            "secret": "should-drop"
        }));
        assert_eq!(sanitized["bundle_id"], "bundle-1");
        assert_eq!(sanitized["size_bytes"], 1234);
        assert_eq!(sanitized["redaction_count"], 4);
        assert_eq!(sanitized["included_sources"][0], "heartbeat-journal");
        assert!(sanitized.get("secret").is_none());
    }

    #[tokio::test]
    async fn pull_logs_and_clear_cache_commands_are_queued_and_audited() {
        let repository = crate::test_db::repo().await;
        let token = "d".repeat(32);
        let client_id = "diagnostics-command-client";
        register_command_client(&repository, client_id, &token).await;

        let pulled = set_client_command(
            State(repository.clone()),
            Extension(command_admin()),
            Path(client_id.to_string()),
            Json(CommandRequest {
                action: "pull_logs".into(),
                payload: None,
                ttl_seconds: Some(600),
                _requested_by: None,
            }),
        )
        .await
        .expect("queue pull_logs")
        .0;
        assert_eq!(pulled.action, "pull_logs");

        let cleared = set_client_command(
            State(repository.clone()),
            Extension(command_admin()),
            Path(client_id.to_string()),
            Json(CommandRequest {
                action: "clear_cache".into(),
                payload: None,
                ttl_seconds: Some(600),
                _requested_by: None,
            }),
        )
        .await
        .expect("queue clear_cache")
        .0;
        assert_eq!(cleared.action, "clear_cache");

        let events = repository.list_audit_events(50).await.expect("audit");
        assert!(events.iter().any(|event| event.event_type == "client_pull_logs" && event.outcome == "success"));
        assert!(events.iter().any(|event| event.event_type == "client_clear_cache" && event.outcome == "success"));
        assert!(events.iter().any(|event| event.event_type == "client_command_create"));
    }

    #[tokio::test]
    async fn diagnostics_bundle_upload_list_download_retention_and_auth() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        let data_root = std::env::temp_dir().join(format!("screentra-diag-bundles-{}", Uuid::new_v4()));
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe { std::env::set_var("SIGNAGE_DATA_DIR", &data_root); }

        let repository = crate::test_db::repo().await;
        let token = "e".repeat(32);
        let other = "f".repeat(32);
        let client_id = "diagnostics-bundle-client";
        register_command_client(&repository, client_id, &token).await;
        register_command_client(&repository, "diagnostics-bundle-other", &other).await;

        let queued = set_client_command(
            State(repository.clone()),
            Extension(command_admin()),
            Path(client_id.to_string()),
            Json(CommandRequest {
                action: "pull_logs".into(),
                payload: None,
                ttl_seconds: Some(600),
                _requested_by: None,
            }),
        )
        .await
        .expect("queue pull_logs")
        .0;

        let unauthorized = crate::client_diagnostics::upload_diagnostics_bundle(
            State(repository.clone()),
            Path(client_id.to_string()),
            Query(crate::client_diagnostics::DiagnosticsBundleQuery { command_id: queued.command_id.clone() }),
            HeaderMap::new(),
            axum::body::Bytes::from(gzip_diagnostics_bytes(b"hello")),
        )
        .await
        .expect_err("missing token");
        assert_eq!(unauthorized.0, StatusCode::UNAUTHORIZED);

        let wrong = crate::client_diagnostics::upload_diagnostics_bundle(
            State(repository.clone()),
            Path(client_id.to_string()),
            Query(crate::client_diagnostics::DiagnosticsBundleQuery { command_id: queued.command_id.clone() }),
            command_token_headers(&other),
            axum::body::Bytes::from(gzip_diagnostics_bytes(b"hello")),
        )
        .await
        .expect_err("other client token");
        assert_eq!(wrong.0, StatusCode::UNAUTHORIZED);

        let plain = crate::client_diagnostics::upload_diagnostics_bundle(
            State(repository.clone()),
            Path(client_id.to_string()),
            Query(crate::client_diagnostics::DiagnosticsBundleQuery { command_id: None }),
            command_token_headers(&token),
            axum::body::Bytes::from_static(b"not-gzip"),
        )
        .await
        .expect_err("plain body");
        assert_eq!(plain.0, StatusCode::BAD_REQUEST);

        let oversized = vec![0x1f, 0x8b];
        let mut huge = oversized;
        huge.extend(std::iter::repeat(0u8).take(crate::client_diagnostics::MAX_BUNDLE_BYTES));
        let too_big = crate::client_diagnostics::upload_diagnostics_bundle(
            State(repository.clone()),
            Path(client_id.to_string()),
            Query(crate::client_diagnostics::DiagnosticsBundleQuery { command_id: None }),
            command_token_headers(&token),
            axum::body::Bytes::from(huge),
        )
        .await
        .expect_err("oversized");
        assert_eq!(too_big.0, StatusCode::PAYLOAD_TOO_LARGE);

        let uploaded = crate::client_diagnostics::upload_diagnostics_bundle(
            State(repository.clone()),
            Path(client_id.to_string()),
            Query(crate::client_diagnostics::DiagnosticsBundleQuery { command_id: queued.command_id.clone() }),
            command_token_headers(&token),
            axum::body::Bytes::from(gzip_diagnostics_bytes(b"redacted logs")),
        )
        .await
        .expect("upload")
        .0;
        let bundle_id = uploaded["bundle_id"].as_str().unwrap().to_string();
        assert_eq!(uploaded["command_id"], queued.command_id.clone().unwrap());
        assert!(uploaded["size_bytes"].as_u64().unwrap() > 0);

        let listed = crate::client_diagnostics::list_diagnostics_bundles(
            State(repository.clone()),
            Path(client_id.to_string()),
        )
        .await
        .expect("list")
        .0;
        assert_eq!(listed["count"], 1);
        assert_eq!(listed["bundles"][0]["bundle_id"], bundle_id);
        assert_eq!(listed["bundles"][0]["requested_by"], "fleet-admin");

        let download = crate::client_diagnostics::download_diagnostics_bundle(
            State(repository.clone()),
            Extension(command_admin()),
            Path((client_id.to_string(), bundle_id.clone())),
        )
        .await
        .expect("download");
        assert_eq!(
            download.headers().get(axum::http::header::CONTENT_DISPOSITION).and_then(|v| v.to_str().ok()).unwrap_or(""),
            format!("attachment; filename=\"{bundle_id}.tar.gz\"")
        );

        let events = repository.list_audit_events(50).await.expect("audit");
        assert!(events.iter().any(|event| event.event_type == "client_diagnostics_download" && event.outcome == "success"));

        repository
            .insert_diagnostics_bundle(
                "expired-bundle",
                client_id,
                None,
                "expired-bundle.tar.gz",
                12,
                "abc",
                "2020-01-01T00:00:00Z",
                "2020-01-02T00:00:00Z",
                Some("fleet-admin"),
            )
            .await
            .expect("insert expired");
        let expired_path = data_root.join("client-diagnostics").join(client_id).join("expired-bundle.tar.gz");
        std::fs::create_dir_all(expired_path.parent().unwrap()).unwrap();
        std::fs::write(&expired_path, gzip_diagnostics_bytes(b"old")).unwrap();
        let listed_after = crate::client_diagnostics::list_diagnostics_bundles(
            State(repository.clone()),
            Path(client_id.to_string()),
        )
        .await
        .expect("list after prune")
        .0;
        assert_eq!(listed_after["count"], 1);
        assert!(!expired_path.exists());

        if let Some(value) = old_data_dir {
            unsafe { std::env::set_var("SIGNAGE_DATA_DIR", value); }
        } else {
            unsafe { std::env::remove_var("SIGNAGE_DATA_DIR"); }
        }
        let _ = std::fs::remove_dir_all(&data_root);
    }

    #[tokio::test]
    async fn prefetch_manifest_is_optional_on_config_and_by_hash_supports_range() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        let _env = CheckinEnvGuard::clear();
        let data_root = std::env::temp_dir().join(format!("screentra-prefetch-{}", Uuid::new_v4()));
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_root);
        }
        std::fs::create_dir_all(data_root.join("uploads/images")).unwrap();
        std::fs::create_dir_all(data_root.join("trash")).unwrap();

        let state = crate::test_db::runtime_state().await;
        let repository = state.client_repository();
        let token = "p".repeat(32);
        let client_id = "prefetch-client";
        register_checkin_client(&repository, client_id, &token).await;
        let payload: ClientRegisterRequest = serde_json::from_value(serde_json::json!({
            "client_id": client_id,
            "hostname": client_id,
            "client_agent": true,
            "client_auth_token": token,
            "displays": [{
                "display_index": 0,
                "connector": "HDMI-A-1",
                "label": "Main",
                "width": 1920,
                "height": 1080,
                "enabled": true
            }]
        }))
        .unwrap();
        let _ = register_client(
            State(state.clone()),
            HeaderMap::new(),
            Uri::from_static("/api/clients/register"),
            Json(payload),
        )
        .await;

        crate::media_catalog::store_hashed_bytes(
            &state.postgres_store(),
            "images",
            "prefetch.png",
            Some("prefetch.png"),
            "png",
            b"prefetch-bytes",
        )
        .await
        .unwrap();
        let digest = crate::media_catalog::sha256_bytes(b"prefetch-bytes");
        let mut layout = sample_layout("prefetch-layout", "Prefetch Layout");
        layout.widgets = vec![Widget {
            id: "img-1".to_string(),
            widget_type: WidgetType::Image,
            x: 0.0,
            y: 0.0,
            w: 50.0,
            h: 50.0,
            z: 1,
            props: serde_json::json!({"url": "/uploads/images/prefetch.png"}),
        }];
        repository.save_layout(&layout).await.unwrap();
        repository
            .set_display_layout(client_id, 0, Some(&layout.id))
            .await
            .unwrap();
        repository
            .set_client_assignment(client_id, Some(&layout.id))
            .await
            .unwrap();

        crate::response_cache::reset_for_test();
        let auth = crate::auth::AuthState::from_env();
        let headers = client_headers(&token);
        let config = get_client_display_config(
            State(repository.clone()),
            Extension(auth.clone()),
            headers.clone(),
            Path((client_id.to_string(), 0)),
        )
        .await
        .expect("display config");
        let (status, _, body) = handler_json_and_etag(config).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["client_id"], client_id);
        assert!(body.get("layout").is_some());
        assert!(body.get("next_checkin_seconds").is_some());
        let assets = body["prefetch_assets"].as_array().expect("prefetch_assets");
        assert_eq!(assets.len(), 1);
        assert_eq!(assets[0]["sha256"], digest);
        assert_eq!(assets[0]["url"], format!("/media/by-hash/{digest}"));
        assert!(body["prefetch_manifest_version"].as_str().unwrap().len() == 64);
        assert_eq!(body["prefetch_lookahead_hours"], 24);
        assert_eq!(body["prefetch_quiet_window"]["quiet_mbps"], 8.0);
        assert_eq!(body["prefetch_quiet_window"]["normal_mbps"], 2.0);

        let client_config = get_client_config(
            State(repository.clone()),
            Extension(auth),
            headers,
            Path(client_id.to_string()),
        )
        .await
        .expect("client config");
        let (_, _, client_body) = handler_json_and_etag(client_config).await;
        assert!(client_body.get("prefetch_assets").is_some());
        assert!(client_body.get("assigned_layout_id").is_some());

        let full =
            serve_media_by_hash(State(state.clone()), HeaderMap::new(), Path(digest.clone())).await;
        assert_eq!(full.status(), StatusCode::OK);
        assert_eq!(
            full.headers()
                .get(axum::http::header::ETAG)
                .and_then(|value| value.to_str().ok()),
            Some(format!("\"{digest}\"").as_str())
        );
        assert_eq!(
            full.headers()
                .get(axum::http::header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("public, max-age=31536000, immutable")
        );
        let full_len = full
            .headers()
            .get(axum::http::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let full_bytes = axum::body::to_bytes(full.into_body(), 1024).await.unwrap();
        assert_eq!(&full_bytes[..], b"prefetch-bytes");
        assert_eq!(full_len.as_deref(), Some("14"));

        let mut range_headers = HeaderMap::new();
        range_headers.insert(axum::http::header::RANGE, "bytes=0-3".parse().unwrap());
        let partial =
            serve_media_by_hash(State(state.clone()), range_headers, Path(digest.clone())).await;
        assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            partial
                .headers()
                .get(axum::http::header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok()),
            Some("bytes 0-3/14")
        );
        let partial_bytes = axum::body::to_bytes(partial.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(&partial_bytes[..], b"pref");

        let missing = serve_media_by_hash(
            State(state.clone()),
            HeaderMap::new(),
            Path("ab".repeat(32)),
        )
        .await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        let traversal = serve_media_by_hash(
            State(state.clone()),
            HeaderMap::new(),
            Path("../etc/passwd".to_string()),
        )
        .await;
        assert_eq!(traversal.status(), StatusCode::NOT_FOUND);

        let settings = get_prefetch_settings(State(repository.clone())).await;
        assert_eq!(settings.0.lookahead_hours, 24);
        let saved = put_prefetch_settings(
            State(repository.clone()),
            Json(crate::prefetch::PrefetchSettings {
                lookahead_hours: 12,
                quiet_start: Some("22:00".into()),
                quiet_end: Some("06:00".into()),
                quiet_mbps: 8.0,
                normal_mbps: 2.0,
            }),
        )
        .await
        .unwrap();
        assert_eq!(saved.0.lookahead_hours, 12);

        let summary = get_client_prefetch_summary(State(repository.clone()), None, Path(client_id.to_string()))
            .await
            .unwrap()
            .0;
        assert_eq!(summary["asset_count"], 1);
        assert_eq!(summary["staged_status"], "not reported yet");

        let staged: ClientRegisterRequest = serde_json::from_value(serde_json::json!({
            "client_id": client_id,
            "hostname": client_id,
            "client_agent": true,
            "client_auth_token": token,
            "prefetch": {
                "ready": 1,
                "total": 1,
                "bytes_ready": 14,
                "bytes_total": 14,
                "last_error": null,
                "cache_bytes": 14,
                "quota_bytes": 2147483648u64
            }
        }))
        .unwrap();
        let _ = register_client(
            State(state.clone()),
            HeaderMap::new(),
            Uri::from_static("/api/clients/register"),
            Json(staged),
        )
        .await;
        let listed = connected_clients(
            State(repository.clone()),
            None,
            Query(ClientListQuery::default()),
        )
        .await
        .unwrap()
        .0;
        let listed_client = listed.iter().find(|client| client.id == client_id).unwrap();
        assert_eq!(listed_client.prefetch.as_ref().unwrap()["ready"], 1);
        let summary = get_client_prefetch_summary(State(repository), None, Path(client_id.to_string()))
            .await
            .unwrap()
            .0;
        assert_eq!(summary["staged_status"], "1 of 1 staged");
        assert_eq!(summary["prefetch"]["cache_bytes"], 14);

        if let Some(value) = old_data_dir {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }
        let _ = std::fs::remove_dir_all(&data_root);
    }
}

#[cfg(test)]
/// Offline stand-in for the resolver: IP literals resolve to themselves and names to a public
/// documentation-range address, so these tests do not depend on live DNS.
fn validate_offline(url: &str) -> Result<(String, u16, std::net::IpAddr), String> {
    let (host, port) = parse_proxy_target(url)?;
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let ip = bare
        .parse::<std::net::IpAddr>()
        .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::new(93, 184, 215, 14)));
    pin_proxy_target(host, port, &[ip])
}

#[test]
fn pin_proxy_target_rejects_names_that_resolve_to_private_addresses() {
    let private = std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 5));
    let public = std::net::IpAddr::V4(std::net::Ipv4Addr::new(93, 184, 215, 14));
    assert!(pin_proxy_target("cal.example".into(), 443, &[public, private]).is_err());
    assert!(pin_proxy_target("cal.example".into(), 443, &[]).is_err());
    assert_eq!(pin_proxy_target("cal.example".into(), 443, &[public]).unwrap().2, public);
}

#[test
]
fn validate_proxy_url_rejects_disallowed_schemes() {
    for bad in [
        "file:///etc/passwd",
        "ftp://example.com/foo",
        "gopher://example.com/",
        "javascript:alert(1)",
        "https://user:password@example.com/cal.ics",
    ] {
        assert!(validate_offline(bad).is_err(), "should reject {:?}", bad);
    }
}

#[test]
fn validate_proxy_url_rejects_localhost_aliases() {
    for bad in [
        "http://localhost/cal.ics",
        "http://Localhost/cal.ics",
        "http://x.localhost/cal.ics",
        "http://printer.local/cal.ics",
    ] {
        let r = validate_offline(bad);
        assert!(r.is_err(), "should reject {:?}, got {:?}", bad, r);
    }
}

#[test]
fn validate_proxy_url_rejects_loopback_ip_literals() {
    for bad in [
        "http://127.0.0.1/cal.ics",
        "http://127.255.255.254/cal.ics",
        "http://[::1]/cal.ics",
        "http://[::]/cal.ics",
    ] {
        let r = validate_offline(bad);
        assert!(r.is_err(), "should reject {:?}, got {:?}", bad, r);
    }
}

#[test]
fn validate_proxy_url_rejects_private_ip_literals() {
    for bad in [
        "http://10.0.0.1/cal.ics",
        "http://192.168.1.1/cal.ics",
        "http://172.16.0.1/cal.ics",
        "http://169.254.169.254/latest/meta-data/", // AWS link-local
        "http://[fc00::1]/cal.ics",
        "http://[fd00::1]/cal.ics",
        "http://[fe80::1]/cal.ics",
    ] {
        let r = validate_offline(bad);
        assert!(r.is_err(), "should reject {:?}, got {:?}", bad, r);
    }
}

#[test]
fn validate_proxy_url_rejects_malformed() {
    for bad in ["", "not a url", "http://"] {
        assert!(validate_offline(bad).is_err(), "should reject {:?}", bad);
    }
}

#[test]
fn validate_proxy_url_rejects_oversized_and_control_input() {
    assert!(validate_offline(&format!("https://example.com/{}", "x".repeat(2048))).is_err());
    assert!(validate_offline("https://example.com/cal.ics\n").is_err());
}
#[test]
fn validate_proxy_url_accepts_public_http_https() {
    // Hermetic: the offline resolver maps names to a public address.
    for ok in ["https://example.com/cal.ics", "http://example.com/cal.ics"] {
        let r = validate_offline(ok);
        assert!(r.is_ok(), "should accept {:?}, got {:?}", ok, r);
    }
}

#[test]
fn interactive_normalize_field_caps_length_and_rejects_control_chars() {
    // Under cap passes through.
    assert_eq!(normalize_field("hello", 64).unwrap(), "hello");
    // Empty returns empty.
    assert_eq!(normalize_field("", 64).unwrap(), "");
    // At cap passes.
    let s = "a".repeat(64);
    assert_eq!(normalize_field(&s, 64).unwrap().len(), 64);
    // Over cap fails.
    let s = "a".repeat(65);
    assert!(normalize_field(&s, 64).is_err());
    // Control char fails.
    assert!(normalize_field("a\nb", 64).is_err());
    assert!(normalize_field("a\t", 64).is_err());
}

#[test]
fn interactive_resolve_client_id_prefers_header_over_body() {
    assert_eq!(
        resolve_client_id(Some("header-id"), Some("body-id")),
        "header-id"
    );
    assert_eq!(resolve_client_id(None, Some("body-id")), "body-id");
    assert_eq!(resolve_client_id(Some(""), Some("body-id")), "body-id");
    assert_eq!(resolve_client_id(None, None), "unknown");
}

#[test]
fn interactive_resolve_client_id_strips_control_chars_and_caps() {
    let mut big = "a".repeat(200);
    big.push('\n');
    let out = resolve_client_id(Some(&big), None);
    assert_eq!(out.len(), 64);
    assert!(!out.contains('\n'));
}

#[test]
fn interactive_metadata_and_query_filters_are_bounded() {
    assert!(normalize_field("192.0.2.1", MAX_CLIENT_ADDRESS_LEN).is_ok());
    assert!(normalize_field(&"x".repeat(MAX_CLIENT_ADDRESS_LEN + 1), MAX_CLIENT_ADDRESS_LEN).is_err());
    assert!(validate_interactive_submissions_query(&InteractiveSubmissionsQuery {
        limit: Some(100),
        client_id: Some("client-1".to_string()),
        page_id: Some("layout-1".to_string()),
        status: Some("pending".to_string()),
    })
    .is_ok());
    assert!(validate_interactive_submissions_query(&InteractiveSubmissionsQuery {
        status: Some("unexpected".to_string()),
        ..Default::default()
    })
    .is_err());
    assert!(validate_interactive_submissions_query(&InteractiveSubmissionsQuery {
        client_id: Some("x".repeat(MAX_CLIENT_ID_LEN + 1)),
        ..Default::default()
    })
    .is_err());
}

#[test]
fn interactive_validate_collected_at_accepts_valid_and_rejects_invalid() {
    assert!(validate_collected_at(Some("2026-08-01T20:14:33-04:00")).is_ok());
    assert!(validate_collected_at(Some("2026-08-01T20:14:33Z")).is_ok());
    assert!(validate_collected_at(None).is_ok()); // server fills now
    assert!(validate_collected_at(Some("")).is_ok()); // empty -> now
    assert!(validate_collected_at(Some("yesterday")).is_err());
    assert!(validate_collected_at(Some("1234567890")).is_err());
}

#[test]
fn interactive_validate_payload_button_accepts_canonical_shape() {
    let p = serde_json::json!({ "values": {"name": "Alice"}, "acknowledged": true });
    let s = validate_payload("button", &p).unwrap();
    assert!(s.contains("\"values\""));
    assert!(s.contains("\"Alice\""));
    assert!(s.contains("\"acknowledged\":true"));
}

#[test]
fn interactive_validate_payload_button_rejects_non_object() {
    let p = serde_json::json!("just a string");
    assert!(validate_payload("button", &p).is_err());
    let p = serde_json::json!(42);
    assert!(validate_payload("button", &p).is_err());
}

#[test]
fn interactive_validate_payload_button_rejects_oversized_values() {
    // 5 KiB string in values
    let big = "a".repeat(5 * 1024);
    let p = serde_json::json!({ "values": {"x": big} });
    let err = validate_payload("button", &p).unwrap_err();
    assert!(err.contains("exceeds"), "got: {err}");
}

#[test]
fn interactive_validate_payload_textbox_dropdown_radio_caps_string() {
    assert!(validate_payload("textbox", &serde_json::json!("hi")).is_ok());
    assert!(validate_payload("dropdown", &serde_json::json!("opt")).is_ok());
    assert!(validate_payload("radio", &serde_json::json!("one")).is_ok());
    // Wrong type
    assert!(validate_payload("textbox", &serde_json::json!(1)).is_err());
    // Multi-line answers longer than the old 256-byte cap are kept...
    let long = "a".repeat(1_000);
    assert!(validate_payload("textbox", &serde_json::json!(long)).is_ok());
    // ...up to 4 KiB.
    let big = "a".repeat(4 * 1024 + 1);
    assert!(validate_payload("textbox", &serde_json::json!(big)).is_err());
}

#[test]
fn interactive_validate_payload_checkbox_requires_bool() {
    assert!(validate_payload("checkbox", &serde_json::json!(true)).is_ok());
    assert!(validate_payload("checkbox", &serde_json::json!(false)).is_ok());
    assert!(validate_payload("checkbox", &serde_json::json!("yes")).is_err());
}

#[test]
fn interactive_validate_payload_checkbox_list_caps_items_and_strings() {
    let arr: Vec<&str> = (0..64).map(|_| "x").collect();
    let p = serde_json::json!(arr);
    assert!(validate_payload("checkbox-list", &p).is_ok());

    let arr: Vec<&str> = (0..65).map(|_| "x").collect();
    let p = serde_json::json!(arr);
    assert!(validate_payload("checkbox-list", &p).is_err());

    let big = "a".repeat(129);
    let p = serde_json::json!(vec![big.as_str()]);
    assert!(validate_payload("checkbox-list", &p).is_err());

    // Non-string item
    let p = serde_json::json!(vec![1, 2, 3]);
    assert!(validate_payload("checkbox-list", &p).is_err());
}

#[cfg(test)]
mod signed_client_package_http_tests {
    use super::*;
    use axum::{body::{to_bytes, Body}, http::{header, Request}};
    use flate2::{write::GzEncoder, Compression};
    use sha2::{Digest, Sha256};
    use std::{fs, path::{Path, PathBuf}, process::Command, sync::Mutex};
    use tar::Builder;

    struct Fixture {
        root: PathBuf,
        addon_dir: PathBuf,
        old_data_root: Option<std::ffi::OsString>,
        old_public_key: Option<std::ffi::OsString>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
            unsafe {
                match self.old_data_root.take() {
                    Some(value) => std::env::set_var("SIGNAGE_DATA_DIR", value),
                    None => std::env::remove_var("SIGNAGE_DATA_DIR"),
                }
                match self.old_public_key.take() {
                    Some(value) => std::env::set_var("SCREENTRA_CAST_ADDON_SIGNING_PUBKEY", value),
                    None => std::env::remove_var("SCREENTRA_CAST_ADDON_SIGNING_PUBKEY"),
                }
            }
        }
    }

    fn setup_fixture() -> (Fixture, PathBuf) {
        let root = std::env::temp_dir().join(format!("screentra-addon-http-{}", Uuid::new_v4()));
        let data_root = root.join("data");
        let private_key = root.join("addon-signing.key");
        let public_key = root.join("addon-signing.pub");
        fs::create_dir_all(&root).unwrap();
        assert!(Command::new("/usr/bin/openssl")
            .args(["genpkey", "-algorithm", "ED25519", "-out"])
            .arg(&private_key)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("/usr/bin/openssl")
            .args(["pkey", "-in"])
            .arg(&private_key)
            .args(["-pubout", "-out"])
            .arg(&public_key)
            .status()
            .unwrap()
            .success());
        let fixture = Fixture {
            addon_dir: data_root.join("addons/example.weather"),
            old_data_root: std::env::var_os("SIGNAGE_DATA_DIR"),
            old_public_key: std::env::var_os("SCREENTRA_CAST_ADDON_SIGNING_PUBKEY"),
            root,
        };
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_root);
            std::env::set_var("SCREENTRA_CAST_ADDON_SIGNING_PUBKEY", &public_key);
        }
        (fixture, private_key)
    }

    fn package(
        root: &Path,
        private_key: &Path,
        id: &str,
        version: &str,
        signed_payload: &[u8],
        archive_payload: &[u8],
    ) -> PathBuf {
        let package_root = root.join(format!("package-{}", Uuid::new_v4()));
        let client_root = package_root.join("client");
        fs::create_dir_all(&client_root).unwrap();
        let manifest = serde_json::json!({
            "schema_version": 1,
            "id": id,
            "name": "HTTP package",
            "description": "signed HTTP test package",
            "version": version,
            "kind": "client_extension",
            "widget_types": [],
            "permissions": [],
            "client_capabilities": [],
            "client_entrypoint": "client/index.js",
            "client_sha256": format!("{:x}", Sha256::digest(signed_payload)),
            "client_api_version": "1"
        });
        let manifest_path = package_root.join("manifest.json");
        fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
        let signature_path = package_root.join("manifest.sig");
        assert!(Command::new("/usr/bin/openssl")
            .args(["pkeyutl", "-sign", "-rawin", "-inkey"])
            .arg(private_key)
            .args(["-in"])
            .arg(&manifest_path)
            .args(["-out"])
            .arg(&signature_path)
            .status()
            .unwrap()
            .success());
        fs::write(client_root.join("index.js"), archive_payload).unwrap();
        let archive = root.join(format!("package-{}.tar.gz", Uuid::new_v4()));
        let archive_file = fs::File::create(&archive).unwrap();
        let encoder = GzEncoder::new(archive_file, Compression::default());
        let mut builder = Builder::new(encoder);
        builder.append_path_with_name(&manifest_path, "manifest.json").unwrap();
        builder.append_path_with_name(&signature_path, "manifest.sig").unwrap();
        builder.append_dir_all("client", &client_root).unwrap();
        builder.into_inner().unwrap().finish().unwrap();
        archive
    }

    fn multipart_request(method: &str, archive: &[u8]) -> Request<Body> {
        let boundary = "signed-package-test-boundary";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"package\"; filename=\"addon.tar.gz\"\r\nContent-Type: application/gzip\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(archive);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        Request::builder()
            .method(method)
            .uri("/api/addons/package")
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap()
    }

    async fn send(app: &Router, method: &str, archive: &Path) -> (StatusCode, String) {
        let response = app
            .clone()
            .oneshot(multipart_request(method, &fs::read(archive).unwrap()))
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn addon_package_upload_rejects_oversized_payload() {
        let app = rollback_app("admin").await;
        let oversized = vec![0u8; 8 * 1024 * 1024 + 1];
        let response = app
            .oneshot(multipart_request("POST", &oversized))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        assert!(
            String::from_utf8(body.to_vec()).unwrap().contains("too large"),
            "unexpected response body: {}",
            String::from_utf8_lossy(&body)
        );
    }

    fn rollback_request(id: &str) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri(format!("/api/addons/package/{id}/rollback"))
            .body(Body::empty())
            .unwrap()
    }

    async fn send_rollback(app: &Router, id: &str) -> (StatusCode, String) {
        let response = app.clone().oneshot(rollback_request(id)).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    async fn rollback_app(role: &str) -> Router {
        rollback_app_with_state(role, crate::test_db::runtime_state().await)
    }

    fn rollback_app_with_state(role: &str, state: RuntimeState) -> Router {
        Router::new()
            .route(
                "/api/addons/package",
                post(upload_addon_package).put(update_addon_package),
            )
            .route(
                "/api/addons/package/{id}/rollback",
                post(rollback_signed_client_package_handler),
            )
            .route("/api/addons/{id}/rollback", post(rollback_addon_handler))
            .layer(Extension(crate::middleware::AuthenticatedPrincipal {
                username: "test-user".to_string(),
                role: role.to_string(),
            }))
            .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
            .with_state(state)
    }

    #[tokio::test]
    async fn signed_client_package_http_rollback_audits_success_without_package_contents() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let (fixture, private_key) = setup_fixture();
        let state = crate::test_db::runtime_state().await;
        let app = rollback_app_with_state("admin", state.clone());
        let old_payload = b"window.ScreentraAddon = { version: '0.1.0' };\\n";
        let new_payload = b"window.ScreentraAddon = { version: '0.2.0' };\\n";

        let install = package(
            &fixture.root,
            &private_key,
            "example.weather",
            "0.1.0",
            old_payload,
            old_payload,
        );
        let (status, body) = send(&app, "POST", &install).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let update = package(
            &fixture.root,
            &private_key,
            "example.weather",
            "0.2.0",
            new_payload,
            new_payload,
        );
        let (status, body) = send(&app, "PUT", &update).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let (status, body) = send_rollback(&app, "example.weather").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let events = state
            .client_repository()
            .list_audit_events(10)
            .await
            .expect("read rollback audit row");
        let events: Vec<_> = events.into_iter().filter(|e| e.event_type.ends_with("rollback")).collect();
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.actor.as_deref(), Some("test-user"));
        assert_eq!(event.role.as_deref(), Some("admin"));
        assert_eq!(event.event_type, "signed_client_package_rollback");
        assert_eq!(event.target.as_deref(), Some("example.weather"));
        assert_eq!(event.outcome, "success");
        assert_eq!(event.detail, None);
        assert!(!event.event_type.contains("window.ScreentraAddon"));
        assert!(!event.target.as_deref().unwrap().contains("client/index.js"));
        drop(state);
    }

    #[tokio::test]
    async fn signed_client_package_http_rollback_is_inert_and_preserves_state() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let (fixture, private_key) = setup_fixture();
        let old_payload = b"window.ScreentraAddon = { version: '0.1.0' };\\n";
        let new_payload = b"window.ScreentraAddon = { version: '0.2.0' };\\n";
        let app = rollback_app("admin").await;

        let install = package(
            &fixture.root,
            &private_key,
            "example.weather",
            "0.1.0",
            old_payload,
            old_payload,
        );
        let (status, body) = send(&app, "POST", &install).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        crate::addons::set_enabled("example.weather", false).unwrap();

        let update = package(
            &fixture.root,
            &private_key,
            "example.weather",
            "0.2.0",
            new_payload,
            new_payload,
        );
        let (status, body) = send(&app, "PUT", &update).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!serde_json::from_str::<AddonRecord>(&body).unwrap().enabled);
        assert_eq!(fs::read(fixture.addon_dir.join("client/index.js")).unwrap(), new_payload);

        let (status, body) = send_rollback(&app, "example.weather").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let restored: AddonRecord = serde_json::from_str(&body).unwrap();
        assert_eq!(restored.manifest.version, "0.1.0");
        assert!(!restored.enabled);
        assert_eq!(fs::read(fixture.addon_dir.join("client/index.js")).unwrap(), old_payload);
        assert!(!fixture.root.join("javascript-executed").exists());
        assert!(!fixture.root.join("process-executed").exists());
    }

    #[tokio::test]
    async fn signed_client_package_http_rollback_rejects_tampered_or_missing_backup() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let (fixture, private_key) = setup_fixture();
        let state = crate::test_db::runtime_state().await;
        let app = rollback_app_with_state("admin", state.clone());
        let old_payload = b"window.ScreentraAddon = { version: '0.1.0' };\\n";
        let new_payload = b"window.ScreentraAddon = { version: '0.2.0' };\\n";
        let install = package(
            &fixture.root,
            &private_key,
            "example.weather",
            "0.1.0",
            old_payload,
            old_payload,
        );
        let (status, body) = send(&app, "POST", &install).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        crate::addons::set_enabled("example.weather", false).unwrap();
        let update = package(
            &fixture.root,
            &private_key,
            "example.weather",
            "0.2.0",
            new_payload,
            new_payload,
        );
        let (status, body) = send(&app, "PUT", &update).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let rollback_dir = fixture
            .addon_dir
            .parent()
            .unwrap()
            .join(".rollback")
            .join("example.weather");
        let manifest_path = rollback_dir.join("manifest.json");
        let mut manifest: serde_json::Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest["name"] = serde_json::Value::String("tampered rollback".to_string());
        fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let (status, _) = send_rollback(&app, "example.weather").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(fs::read(fixture.addon_dir.join("client/index.js")).unwrap(), new_payload);
        let events = state
            .client_repository()
            .list_audit_events(10)
            .await
            .expect("read signed rollback failure audit row");
        let events: Vec<_> = events.into_iter().filter(|e| e.event_type.ends_with("rollback")).collect();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "signed_client_package_rollback");
        assert_eq!(events[0].outcome, "failure");
        assert_eq!(events[0].detail.as_deref(), Some("rollback rejected"));

        fs::remove_dir_all(&rollback_dir).unwrap();
        let (status, _) = send_rollback(&app, "example.weather").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(fs::read(fixture.addon_dir.join("client/index.js")).unwrap(), new_payload);
        let events = state
            .client_repository()
            .list_audit_events(10)
            .await
            .expect("read missing signed rollback failure audit row");
        let events: Vec<_> = events.into_iter().filter(|e| e.event_type.ends_with("rollback")).collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].event_type, "signed_client_package_rollback");
        assert_eq!(events[1].outcome, "failure");
        assert_eq!(events[1].detail.as_deref(), Some("rollback rejected"));
    }

    #[tokio::test]
    async fn signed_client_package_http_rollback_rejects_bad_identity_and_non_admin() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let (fixture, private_key) = setup_fixture();
        let admin_app = rollback_app("admin").await;
        let old_payload = b"window.ScreentraAddon = { version: '0.1.0' };\\n";
        let install = package(
            &fixture.root,
            &private_key,
            "example.weather",
            "0.1.0",
            old_payload,
            old_payload,
        );
        let (status, body) = send(&admin_app, "POST", &install).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let (status, _) = send_rollback(&admin_app, "bad%20identity").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = send_rollback(&admin_app, "%2e%2e%2fexample.weather").await;
        assert!(matches!(status, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND));
        assert_eq!(fs::read(fixture.addon_dir.join("client/index.js")).unwrap(), old_payload);

        let operator_app = rollback_app("operator").await;
        let (status, _) = send_rollback(&operator_app, "example.weather").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(fs::read(fixture.addon_dir.join("client/index.js")).unwrap(), old_payload);
    }

    #[tokio::test]
    async fn declarative_addon_http_rollback_restores_manifest_and_audits_success() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let root = std::env::temp_dir().join(format!("screentra-declarative-http-{}", Uuid::new_v4()));
        let data_dir = root.join("data");
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe { std::env::set_var("SIGNAGE_DATA_DIR", &data_dir); }
        let addon_id = format!("example.http.{}", Uuid::new_v4().simple());
        let initial = AddonManifest {
            schema_version: 1,
            id: addon_id.clone(),
            name: "HTTP declarative test".to_string(),
            description: "metadata-only rollback test".to_string(),
            version: "0.1.0".to_string(),
            kind: "declarative".to_string(),
            min_server_version: None,
            min_client_version: None,
            widget_types: Vec::new(),
            permissions: Vec::new(),
            client_capabilities: Vec::new(),
            data_contract: None,
            client_entrypoint: None,
            server_entrypoint: None,
            trusted_service: None,
            client_service: None,
            client_sha256: None,
            client_api_version: None,
            admin_pages: Vec::new(),
        };
        crate::addons::install(initial.clone()).expect("install declarative test addon");
        let mut updated = initial;
        updated.version = "0.2.0".to_string();
        updated.name = "Updated HTTP declarative test".to_string();
        crate::addons::update(updated).expect("update declarative test addon");

        let state = crate::test_db::runtime_state().await;
        let operator_app = rollback_app_with_state("operator", state.clone());
        let denied = operator_app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/addons/{addon_id}/rollback"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);

        let app = rollback_app_with_state("admin", state.clone());
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/addons/{addon_id}/rollback"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let restored: AddonRecord = serde_json::from_slice(&body).expect("rollback response");

        let events = state
            .client_repository()
            .list_audit_events(10)
            .await
            .expect("read addon rollback audit row");
        let events: Vec<_> = events.into_iter().filter(|e| e.event_type.ends_with("rollback")).collect();
        if let Some(value) = old_data_dir {
            unsafe { std::env::set_var("SIGNAGE_DATA_DIR", value); }
        } else {
            unsafe { std::env::remove_var("SIGNAGE_DATA_DIR"); }
        }
        let _ = fs::remove_dir_all(root);

        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        assert_eq!(restored.manifest.version, "0.1.0");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "addon_rollback");
        assert_eq!(events[0].target.as_deref(), Some(addon_id.as_str()));
        assert_eq!(events[0].outcome, "success");
    }

    #[tokio::test]
    async fn declarative_addon_http_rollback_failure_is_audited_without_mutation() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let root = std::env::temp_dir().join(format!("screentra-declarative-http-failure-{}", Uuid::new_v4()));
        let data_dir = root.join("data");
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe { std::env::set_var("SIGNAGE_DATA_DIR", &data_dir); }
        let addon_id = format!("example.http.failure.{}", Uuid::new_v4().simple());
        let initial = AddonManifest {
            schema_version: 1,
            id: addon_id.clone(),
            name: "HTTP declarative failure test".to_string(),
            description: String::new(),
            version: "0.1.0".to_string(),
            kind: "declarative".to_string(),
            min_server_version: None,
            min_client_version: None,
            widget_types: Vec::new(),
            permissions: Vec::new(),
            client_capabilities: Vec::new(),
            data_contract: None,
            client_entrypoint: None,
            server_entrypoint: None,
            trusted_service: None,
            client_service: None,
            client_sha256: None,
            client_api_version: None,
            admin_pages: Vec::new(),
        };
        crate::addons::install(initial).expect("install declarative test addon");

        let state = crate::test_db::runtime_state().await;
        let app = rollback_app_with_state("admin", state.clone());
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/addons/{addon_id}/rollback"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let events = state
            .client_repository()
            .list_audit_events(10)
            .await
            .expect("read addon rollback failure audit row");
        let events: Vec<_> = events.into_iter().filter(|e| e.event_type.ends_with("rollback")).collect();
        let current = crate::addons::list()
            .expect("list addon after rejected rollback")
            .into_iter()
            .find(|record| record.manifest.id == addon_id)
            .expect("current addon remains installed");
        if let Some(value) = old_data_dir {
            unsafe { std::env::set_var("SIGNAGE_DATA_DIR", value); }
        } else {
            unsafe { std::env::remove_var("SIGNAGE_DATA_DIR"); }
        }
        let _ = fs::remove_dir_all(root);

        assert_eq!(status, StatusCode::NOT_FOUND, "{}", String::from_utf8_lossy(&body));
        assert_eq!(current.manifest.version, "0.1.0");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "addon_rollback");
        assert_eq!(events[0].target.as_deref(), Some(addon_id.as_str()));
        assert_eq!(events[0].outcome, "failure");
        assert_eq!(events[0].detail.as_deref(), Some("rollback rejected"));
    }

    #[tokio::test]
    async fn signed_client_package_http_update_is_install_only_and_inert() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let (fixture, private_key) = setup_fixture();
        let old_payload = b"window.ScreentraAddon = { version: '0.1.0' };\\n";
        let new_payload = b"window.ScreentraAddon = { version: '0.2.0' };\\n";
        let app = rollback_app("admin").await;

        let install = package(&fixture.root, &private_key, "example.weather", "0.1.0", old_payload, old_payload);
        let (status, body) = send(&app, "POST", &install).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        crate::addons::set_enabled("example.weather", false).unwrap();

        let attempted_post_update = package(
            &fixture.root,
            &private_key,
            "example.weather",
            "0.2.0",
            new_payload,
            new_payload,
        );
        let (status, _) = send(&app, "POST", &attempted_post_update).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(fs::read(fixture.addon_dir.join("client/index.js")).unwrap(), old_payload);

        let update = package(
            &fixture.root,
            &private_key,
            "example.weather",
            "0.2.0",
            new_payload,
            new_payload,
        );
        let (status, body) = send(&app, "PUT", &update).await;
        assert_eq!(status, StatusCode::OK);
        let record: AddonRecord = serde_json::from_str(&body).unwrap();
        assert_eq!(record.manifest.version, "0.2.0");
        assert!(!record.enabled);
        assert_eq!(fs::read(fixture.addon_dir.join("client/index.js")).unwrap(), new_payload);
        assert!(!fixture.root.join("javascript-executed").exists());

        let tampered = package(
            &fixture.root,
            &private_key,
            "example.weather",
            "0.3.0",
            b"signed payload",
            b"tampered payload",
        );
        let (status, _) = send(&app, "PUT", &tampered).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(fs::read(fixture.addon_dir.join("client/index.js")).unwrap(), new_payload);

        let mismatched = package(
            &fixture.root,
            &private_key,
            "different.extension",
            "0.3.0",
            b"different identity",
            b"different identity",
        );
        let (status, _) = send(&app, "PUT", &mismatched).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(fs::read(fixture.addon_dir.join("client/index.js")).unwrap(), new_payload);

        let same_version = package(
            &fixture.root,
            &private_key,
            "example.weather",
            "0.2.0",
            b"same version",
            b"same version",
        );
        let (status, _) = send(&app, "PUT", &same_version).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(fs::read(fixture.addon_dir.join("client/index.js")).unwrap(), new_payload);
    }
}

#[cfg(test)]
mod audit_validation_tests {
    use super::*;

    fn layout_schedule() -> ScheduleEntry {
        ScheduleEntry {
            id: "s1".into(),
            display: "DP-1".into(),
            layout_id: "layout-1".into(),
            layout_set_id: None,
            day_of_week: crate::schedule::DAY_EVERY,
            day_windows: Vec::new(),
            start_time: "08:00".into(),
            end_time: "17:00".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            action: "switch_layout".into(),
            target_client: None,
            power_state: None,
            display_name: None,
            control_method: None,
            display_index: None,
            brightness: None,
            contrast: None,
            end_action: "none".into(),
        }
    }

    #[test]
    fn schedule_validation_accepts_day_specific_windows_and_rejects_mask_mismatch() {
        let mut entry = layout_schedule();
        entry.day_of_week = (1 << 1) | (1 << 2);
        entry.start_time = "08:30".into();
        entry.end_time = "16:00".into();
        entry.day_windows = (0..7)
            .map(|day| crate::schedule::ScheduleDayWindow {
                day,
                enabled: day == 1 || day == 2,
                intervals: None,
                start_time: if day == 1 { "08:30" } else if day == 2 { "10:00" } else { "09:00" }.into(),
                end_time: if day == 1 { "16:00" } else if day == 2 { "18:30" } else { "17:00" }.into(),
            })
            .collect();
        assert!(validate_schedule_entry(&entry).is_ok());
        entry.day_of_week = 62;
        assert!(validate_schedule_entry(&entry).is_err());
    }

    #[test]
    fn schedule_validation_rejects_overlapping_extra_intervals() {
        use serde_json::{json, Value};

        let make_windows = |monday: Vec<Value>| {
            (0..7)
                .map(|day| {
                    let intervals = if day == 1 {
                        monday.clone()
                    } else {
                        vec![json!({"start_time":"09:00","end_time":"17:00"})]
                    };
                    let first = intervals.first().cloned().unwrap_or_else(|| json!({"start_time":"09:00","end_time":"17:00"}));
                    json!({
                        "day": day,
                        "enabled": day == 1,
                        "start_time": first["start_time"],
                        "end_time": first["end_time"],
                        "intervals": intervals
                    })
                })
                .collect::<Vec<_>>()
        };

        let mut entry = layout_schedule();
        entry.day_of_week = 1 << 1;
        entry.start_time = "08:00".into();
        entry.end_time = "10:00".into();
        entry.day_windows = serde_json::from_value(Value::Array(make_windows(vec![
            json!({"start_time":"08:00","end_time":"10:00"}),
            json!({"start_time":"12:00","end_time":"14:00"}),
        ])))
        .unwrap();
        assert!(validate_schedule_entry(&entry).is_ok());
        entry.day_of_week |= 1 << 2;
        entry.day_windows[2].enabled = true;
        entry.day_windows[2].end_time = "18:00".into();
        assert!(validate_schedule_entry(&entry).is_err(), "each day's legacy fields must mirror its first interval");
        entry.day_of_week = 1 << 1;
        entry.day_windows[2].enabled = false;
        entry.day_windows[2].end_time = "17:00".into();

        entry.day_windows = serde_json::from_value(Value::Array(make_windows(vec![
            json!({"start_time":"08:00","end_time":"10:00"}),
            json!({"start_time":"09:30","end_time":"12:00"}),
        ])))
        .unwrap();
        assert!(validate_schedule_entry(&entry).is_err(), "overlapping windows on one day must be rejected");

        entry.day_of_week = (1 << 1) | (1 << 2);
        entry.day_windows[1].intervals = Some(vec![
            crate::schedule::ScheduleTimeWindow { start_time: "08:00".into(), end_time: "10:00".into() },
            crate::schedule::ScheduleTimeWindow { start_time: "22:00".into(), end_time: "02:00".into() },
        ]);
        entry.day_windows[1].end_time = "10:00".into();
        entry.day_windows[2].enabled = true;
        entry.day_windows[2].start_time = "01:00".into();
        entry.day_windows[2].end_time = "03:00".into();
        entry.day_windows[2].intervals = Some(vec![crate::schedule::ScheduleTimeWindow {
            start_time: "01:00".into(), end_time: "03:00".into(),
        }]);
        assert!(validate_schedule_entry(&entry).is_err(), "overnight intervals must not overlap the following weekday");

        entry.day_of_week = (1 << 6) | (1 << 0);
        entry.day_windows[0].enabled = true;
        entry.day_windows[0].intervals = Some(vec![crate::schedule::ScheduleTimeWindow {
            start_time: "01:00".into(), end_time: "03:00".into(),
        }]);
        entry.day_windows[0].start_time = "01:00".into();
        entry.day_windows[0].end_time = "03:00".into();
        entry.day_windows[1].enabled = false;
        entry.day_windows[6].enabled = true;
        entry.day_windows[6].intervals = Some(vec![crate::schedule::ScheduleTimeWindow {
            start_time: "22:00".into(), end_time: "02:00".into(),
        }]);
        entry.day_windows[6].start_time = "22:00".into();
        entry.day_windows[6].end_time = "02:00".into();
        entry.start_time = "01:00".into();
        entry.end_time = "03:00".into();
        assert!(validate_schedule_entry(&entry).is_err(), "Saturday overnight intervals must be checked against Sunday across the week boundary");
    }

    #[test]
    fn schedule_validation_rejects_malformed_time_and_ambiguous_layout() {
        let mut entry = layout_schedule();
        entry.start_time = "25:00".into();
        assert!(validate_schedule_entry(&entry).is_err());
        entry.start_time = "08:00".into();
        entry.layout_set_id = Some("set-1".into());
        assert!(validate_schedule_entry(&entry).is_err());
    }

    #[test]
    fn schedule_validation_rejects_oversized_identifiers() {
        let mut entry = layout_schedule();
        entry.target_client = Some("x".repeat(129));
        assert!(validate_schedule_entry(&entry).is_err());
        entry = layout_schedule();
        entry.created_at = "x".repeat(65);
        assert!(validate_schedule_entry(&entry).is_err());
        assert!(validate_schedule_id(" ").is_err());
        assert!(validate_schedule_id(&"x".repeat(129)).is_err());
    }


    #[test]
    fn schedule_validation_accepts_client_targeted_power_schedule_without_legacy_display() {
        let mut entry = layout_schedule();
        entry.display.clear();
        entry.layout_id.clear();
        entry.target_client = Some("client-1".into());
        entry.action = "power_off".into();
        entry.power_state = Some("off".into());
        entry.display_index = Some(0);

        assert!(validate_schedule_entry(&entry).is_ok());
    }

    #[test]
    fn schedule_validation_accepts_client_targeted_display_sleep() {
        let mut entry = layout_schedule();
        entry.action = "display_sleep".into();
        entry.layout_id.clear();
        entry.target_client = Some("client-1".into());
        entry.power_state = Some("sleep".into());
        entry.control_method = Some("ddc".into());
        entry.display_index = Some(1);

        assert!(validate_schedule_entry(&entry).is_ok());
    }

    #[test]
    fn schedule_validation_accepts_brightness_only_display_settings() {
        let mut entry = layout_schedule();
        entry.action = "display_settings".into();
        entry.layout_id.clear();
        entry.target_client = Some("client-1".into());
        entry.control_method = Some("ddc".into());
        entry.display_index = Some(2);
        entry.brightness = Some(0);
        assert!(validate_schedule_entry(&entry).is_ok());
    }

    #[test]
    fn schedule_validation_rejects_invalid_display_settings_contract() {
        let mut entry = layout_schedule();
        entry.action = "display_settings".into();
        entry.layout_id.clear();
        entry.target_client = Some("client-1".into());
        entry.control_method = Some("auto".into());
        entry.brightness = Some(50);
        assert!(validate_schedule_entry(&entry).is_err());

        entry.control_method = Some("ddc".into());
        entry.brightness = None;
        entry.contrast = None;
        assert!(validate_schedule_entry(&entry).is_err());

        entry.brightness = Some(101);
        assert!(validate_schedule_entry(&entry).is_err());
    }
    #[test]
    fn schedule_validation_rejects_invalid_power_actions_and_states() {
        let mut entry = layout_schedule();
        entry.layout_id.clear();
        entry.target_client = Some("client-1".into());
        entry.action = "display_sleep".into();
        entry.power_state = Some("on".into());
        assert!(validate_schedule_entry(&entry).is_err());

        entry.action = "power_on".into();
        entry.power_state = Some("sleep".into());
        assert!(validate_schedule_entry(&entry).is_err());

        entry.action = "power_cycle".into();
        entry.power_state = Some("on".into());
        assert!(validate_schedule_entry(&entry).is_err());
    }

    #[test]
    fn schedule_validation_rejects_display_sleep_without_target_client() {
        let mut entry = layout_schedule();
        entry.action = "display_sleep".into();
        entry.layout_id.clear();
        entry.power_state = Some("sleep".into());

        assert!(validate_schedule_entry(&entry).is_err());
    }

    #[test]
    fn schedule_validation_rejects_invalid_display_sleep_controls() {
        let mut entry = layout_schedule();
        entry.action = "display_sleep".into();
        entry.layout_id.clear();
        entry.target_client = Some("client-1".into());
        entry.power_state = Some("sleep".into());

        entry.control_method = Some("invalid".into());
        assert!(validate_schedule_entry(&entry).is_err());

        entry.control_method = Some("ddc".into());
        entry.display_index = Some(64);
        assert!(validate_schedule_entry(&entry).is_err());
    }

    #[test]
    fn schedule_validation_accepts_overnight_power_schedule() {
        let mut entry = layout_schedule();
        entry.action = "power_off".into();
        entry.layout_id.clear();
        entry.target_client = Some("client-1".into());
        entry.power_state = Some("off".into());
        entry.start_time = "22:00".into();
        entry.end_time = "02:00".into();
        assert!(validate_schedule_entry(&entry).is_ok());
    }

    #[test]
    fn layout_set_validation_rejects_empty_ids_and_unbounded_values() {
        let set = LayoutSetWithItems {
            id: "".into(),
            name: "set".into(),
            shuffle: false,
            dwell_secs: 30,
            created_at: "now".into(),
            updated_at: "now".into(),
            items: Vec::new(),
        };
        assert_eq!(validate_layout_set_values(&set), Err(StatusCode::BAD_REQUEST));

        let set = LayoutSetWithItems {
            id: "set-1".into(),
            name: "set".into(),
            shuffle: false,
            dwell_secs: 30,
            created_at: "now".into(),
            updated_at: "now".into(),
            items: vec![LayoutSetEntry {
                id: "entry-1".into(),
                layout_set_id: "set-1".into(),
                layout_id: "layout-1".into(),
                position: 0,
                interval_secs: Some(0),
                transition: None,
                    publish_at: None,
                    expires_at: None,
            }],
        };
        assert_eq!(validate_layout_set_values(&set), Err(StatusCode::BAD_REQUEST));
    }

    #[tokio::test]
    async fn delete_addon_cleans_namespaced_storage_before_registry_removal() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let root = std::env::temp_dir().join(format!("screentra-addon-delete-{}", Uuid::new_v4()));
        let data_dir = root.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe { std::env::set_var("SIGNAGE_DATA_DIR", &data_dir); }
        let addon_id = format!("example.delete.{}", Uuid::new_v4().simple());
        let staged_dir = data_dir.join("trusted-services").join(&addon_id);
        let runtime_dir = data_dir.join("trusted-service-runtime").join(&addon_id);
        let manifest = AddonManifest {
            schema_version: 1,
            id: addon_id.clone(),
            name: "Delete test".to_string(),
            description: String::new(),
            version: "1.0.0".to_string(),
            kind: "declarative".to_string(),
            min_server_version: None,
            min_client_version: None,
            widget_types: Vec::new(),
            permissions: Vec::new(),
            client_capabilities: Vec::new(),
            data_contract: None,
            client_entrypoint: None,
            server_entrypoint: None,
            trusted_service: None,
            client_service: None,
            client_sha256: None,
            client_api_version: None,
            admin_pages: Vec::new(),
        };
        crate::addons::install(manifest).expect("install test addon");
        std::fs::create_dir_all(&staged_dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                data_dir.join("trusted-services"),
                std::fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }
        std::fs::write(staged_dir.join("state.json"), b"staged").unwrap();
        let runtime_root = data_dir.join("trusted-service-runtime");
        std::fs::create_dir_all(&runtime_root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&runtime_root, std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        std::fs::create_dir_all(&runtime_dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        std::fs::write(runtime_dir.join("runtime.json"), b"inert").unwrap();
        let db = crate::test_db::store().await;
        db.set_addon_storage(&addon_id, "settings", "{\"enabled\":true}", "2026-10-15T00:00:00Z")
            .await
            .expect("seed addon storage");
        let removed = delete_addon(
            State(AddonStorageRepository::Postgres(db.clone())),
            State(RuntimeState::postgres(db.clone())),
            Extension(crate::middleware::AuthenticatedPrincipal {
                username: "test-user".to_string(),
                role: "admin".to_string(),
            }),
            Path(addon_id.clone()),
        )
            .await
            .expect("addon removal should succeed");
        assert_eq!(removed, StatusCode::NO_CONTENT);
        assert_eq!(db.get_addon_storage(&addon_id, "settings").await.unwrap(), None);
        assert!(!staged_dir.exists());
        assert!(!runtime_dir.exists());
        assert!(!crate::addons::list().unwrap().iter().any(|record| record.manifest.id == addon_id));
        if let Some(value) = old_data_dir {
            unsafe { std::env::set_var("SIGNAGE_DATA_DIR", value); }
        } else {
            unsafe { std::env::remove_var("SIGNAGE_DATA_DIR"); }
        }
        let _ = std::fs::remove_dir_all(root);
    }

}

#[derive(Clone)]
struct RateLimitLayerState {
    limiter: std::sync::Arc<crate::rate_limit::RateLimiter>,
    runtime_state: RuntimeState,
}

/// Tower layer that throttles public traffic and high-impact authenticated
/// mutations per client IP. High-impact denials are durably audited without
/// retaining request bodies or credentials.
///
/// Returns 429 with `Retry-After: <secs>` when the bucket is exhausted.
/// Buckets:
/// - /api/files/*: 60 requests / 60 seconds / IP
/// - client registration/polling traffic: 120 requests / 60 seconds / authenticated client id
///   (source IP when the caller is unauthenticated)
/// - authenticated client-control mutations: 30 requests / 60 seconds / IP
/// - /api/interactive/submit, /api/data/submit, /api/data/print-label: 60 requests / 60 seconds / IP each
/// - /api/ics-proxy: 30 requests / 300 seconds / IP
async fn rate_limit_files_layer(
    State(layer_state): State<RateLimitLayerState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let path = req.uri().path().to_string();
    let method = req.method().as_str();
    let client_registration = path == "/api/clients/register" || path.ends_with("/enroll");
    let client_control = path.starts_with("/api/clients/")
        && method != "GET"
        && method != "OPTIONS"
        && !client_registration;
    let (bucket, policy) = if path.starts_with("/api/files/") {
        ("files", crate::rate_limit::POLICY_FILES)
    } else if client_control {
        ("client_control", crate::rate_limit::POLICY_CLIENT_CONTROL)
    } else if path.starts_with("/api/clients/") {
        ("clients", crate::rate_limit::POLICY_REGISTER)
    } else if path == "/api/interactive/submit" {
        ("interactive_submit", crate::rate_limit::POLICY_INTERACTIVE_SUBMIT)
    } else if path == "/api/data/submit" {
        ("data_submit", crate::rate_limit::POLICY_INTERACTIVE_SUBMIT)
    } else if path == "/api/data/print-label" {
        ("print_label", crate::rate_limit::POLICY_INTERACTIVE_SUBMIT)
    } else if path == "/api/ics-proxy" {
        ("ics_proxy", crate::rate_limit::POLICY_ICS_PROXY)
    } else if path == "/api/log" {
        ("client_log", crate::rate_limit::POLICY_CLIENT_LOG)
    } else {
        return next.run(req).await;
    };
    let ip = crate::auth::client_ip(req.headers(), crate::auth::peer_addr(req.extensions()));
    let (req, key) = if bucket == "clients" {
        clients_rate_limit_key(req, &layer_state, &ip).await
    } else {
        (req, format!("{}:{}", bucket, ip))
    };
    match layer_state.limiter.check(&key, policy) {
        crate::rate_limit::Decision::Allow => next.run(req).await,
        crate::rate_limit::Decision::Deny { retry_after_secs } => {
            if bucket == "client_control" {
                let principal = req
                    .extensions()
                    .get::<crate::middleware::AuthenticatedPrincipal>();
                let _ = layer_state
                    .runtime_state
                    .client_repository()
                    .record_audit_event(
                        principal.map(|p| p.username.as_str()),
                        principal.map(|p| p.role.as_str()),
                        "rate_limit_reject",
                        Some(bucket),
                        "failure",
                        Some("high-impact rate limit exceeded"),
                        &Utc::now().to_rfc3339(),
                    )
                    .await;
            }
            (
                StatusCode::TOO_MANY_REQUESTS,
                [(
                    axum::http::header::RETRY_AFTER,
                    retry_after_secs.to_string(),
                )],
                format!("Too many {} requests; retry in {}s", bucket, retry_after_secs),
            )
                .into_response()
        }
    }
}

fn client_id_from_clients_path(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/api/clients/")?;
    let id = rest.split('/').next().unwrap_or("");
    if id.is_empty()
        || matches!(
            id,
            "register" | "search" | "assign-bulk" | "command-bulk" | "diagnostics" | "virtual"
        )
    {
        None
    } else {
        Some(id.to_string())
    }
}

fn client_token_from_request(headers: &HeaderMap, body: Option<&[u8]>) -> Option<String> {
    if let Some(token) = headers
        .get("X-SCREENTRA-CLIENT-TOKEN")
        .and_then(|value| value.to_str().ok())
        .filter(|value| (32..=256).contains(&value.len()) && value.is_ascii())
    {
        return Some(token.to_string());
    }
    let body = body?;
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    value
        .get("client_auth_token")
        .and_then(|token| token.as_str())
        .filter(|token| (32..=256).contains(&token.len()) && token.is_ascii())
        .map(str::to_string)
}

async fn clients_rate_limit_key(
    req: axum::extract::Request,
    layer_state: &RateLimitLayerState,
    ip: &str,
) -> (axum::extract::Request, String) {
    let path = req.uri().path().to_string();
    let mut client_id = client_id_from_clients_path(&path);
    let mut body_bytes = None;
    let req = if path == "/api/clients/register" {
        let (parts, body) = req.into_parts();
        match axum::body::to_bytes(body, 256 * 1024).await {
            Ok(bytes) => {
                if client_id.is_none() {
                    client_id = serde_json::from_slice::<serde_json::Value>(&bytes)
                        .ok()
                        .and_then(|value| {
                            value
                                .get("client_id")
                                .and_then(|id| id.as_str())
                                .map(str::trim)
                                .filter(|id| !id.is_empty())
                                .map(str::to_string)
                        });
                }
                body_bytes = Some(bytes.clone());
                axum::extract::Request::from_parts(parts, axum::body::Body::from(bytes))
            }
            Err(_) => axum::extract::Request::from_parts(parts, axum::body::Body::empty()),
        }
    } else {
        req
    };
    if let (Some(client_id), Some(token)) = (
        client_id,
        client_token_from_request(req.headers(), body_bytes.as_deref()),
    ) {
        if crate::heartbeat_buffer::authenticated_client_id(
            &layer_state.runtime_state.client_repository(),
            &client_id,
            &token,
        )
        .await
        {
            return (req, format!("clients:id:{client_id}"));
        }
    }
    (req, format!("clients:{ip}"))
}

/// Tower layer that sets a Content-Security-Policy header on every response.
///
/// Restrictive: default-src 'self', no inline scripts, no eval. Allows
/// unsafe-inline for styles because the editor sets inline styles
/// for widget positioning. Tighten further with a nonce-based approach if
/// needed.
const CSP_HEADER: &str = "default-src 'self'; script-src 'self' https://www.youtube.com; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; img-src 'self' data: blob:; font-src 'self' data: https://fonts.gstatic.com; connect-src 'self' https://www.youtube.com; frame-src 'self' https:; frame-ancestors 'self'; object-src 'none'; base-uri 'self'; form-action 'self'";

async fn csp_layer(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let mut resp = next.run(req).await;
    let value = axum::http::HeaderValue::from_static(CSP_HEADER);
    // A handler that sets its own, stricter policy (sandboxed add-on widget assets)
    // keeps it.  No existing handler sets one, so built-in behavior is unchanged.
    if !resp.headers().contains_key(axum::http::header::CONTENT_SECURITY_POLICY) {
        resp.headers_mut()
            .insert(axum::http::header::CONTENT_SECURITY_POLICY, value);
    }
    resp.headers_mut().insert(
        axum::http::header::X_FRAME_OPTIONS,
        axum::http::HeaderValue::from_static("SAMEORIGIN"),
    );
    // Browsers must not guess a script or HTML type for uploads or JSON. (frame-src stays https: because the
    // webpage widget embeds operator-chosen sites; HSTS is not sent because most installs use self-signed
    // certificates, where it would turn a bypassable certificate warning into a hard lock-out.)
    resp.headers_mut().insert(
        axum::http::header::X_CONTENT_TYPE_OPTIONS,
        axum::http::HeaderValue::from_static("nosniff"),
    );
    resp
}

#[cfg(test)]
mod security_header_tests {
    use axum::{body::Body, http::Request, routing::get, Router};
    use tower::ServiceExt;

    #[tokio::test]
    async fn every_response_carries_csp_frame_and_nosniff_headers() {
        let app = Router::new()
            .route("/x", get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(super::csp_layer));
        let resp = app.oneshot(Request::get("/x").body(Body::empty()).unwrap()).await.unwrap();
        let h = resp.headers();
        assert_eq!(h["x-content-type-options"], "nosniff");
        assert_eq!(h["x-frame-options"], "SAMEORIGIN");
        assert!(h["content-security-policy"].to_str().unwrap().contains("object-src 'none'"));
    }
}

#[derive(Serialize, Deserialize)]
struct ClientDiagnosticsEntry {
    ts: String,
    action: String,
    status: String,
    detail: Option<String>,
    client_id: Option<String>,
    duration_ms: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct ClientDiagnosticsReport {
    generated_at: String,
    browser: Option<serde_json::Value>,
    api: Option<serde_json::Value>,
    checks: Option<Vec<serde_json::Value>>,
    clients: Option<serde_json::Value>,
    totals: Option<serde_json::Value>,
    errors: Option<u64>,
    warnings: Option<u64>,
    event_count: Option<u64>,
    note: Option<String>,
}

#[derive(Deserialize)]
struct ClientDiagnosticsUpload {
    report: Option<ClientDiagnosticsReport>,
    events: Option<Vec<ClientDiagnosticsEntry>>,
    totals: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct ClientDiagnosticsSummary {
    filename: String,
    size_bytes: u64,
    generated_at: String,
    client_count: Option<u64>,
    error_count: Option<u64>,
    warning_count: Option<u64>,
    user: Option<String>,
}

fn client_diagnostics_dir() -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/home/ripley".to_string());
    let dir = std::path::PathBuf::from(home)
        .join(".local")
        .join("share")
        .join("ripley-kiosk")
        .join("diagnostics");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn safe_diag_filename(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
            out.push(c);
        }
    }
    if out.is_empty() {
        "diagnostics".to_string()
    } else {
        out
    }
}

async fn save_client_diagnostics(
    headers: axum::http::HeaderMap,
    AxumJson(body): AxumJson<ClientDiagnosticsUpload>,
) -> Result<AxumJson<ClientDiagnosticsSummary>, (StatusCode, String)> {
    let user = {
        use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
        let tok = crate::auth::extract_token(&headers);
        let username = tok
            .as_deref()
            .and_then(|t| t.rsplit_once(char::from(46)).map(|(body, _)| body))
            .and_then(|body| {
                BASE64
                    .decode(body.as_bytes())
                    .ok()
            })
            .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
            .and_then(|v| v.get("sub").and_then(|s| s.as_str()).map(|s| s.to_string()))
            .unwrap_or_else(|| "authenticated".to_string());
        if username.is_empty() {
            "authenticated".to_string()
        } else {
            username
        }
    };
    let now = chrono::Utc::now();
    let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    let user_part = safe_diag_filename(&user);
    let filename = format!("client-diag-{}-{}.json", user_part, stamp);
    let dir = client_diagnostics_dir();
    let dest = dir.join(&filename);
    let payload = serde_json::json!({
        "saved_at": now.to_rfc3339(),
        "saved_by": user,
        "report": body.report,
        "events": body.events,
        "totals": body.totals,
    });
    let body_bytes = serde_json::to_vec_pretty(&payload)
        .map_err(|_| internal_server_error())?;
    std::fs::write(&dest, &body_bytes).map_err(|_| internal_server_error())?;
    let size = body_bytes.len() as u64;
    // Best-effort DB linkage: log to a diagnostics table if present, otherwise just keep the file.
    let client_count = body
        .report
        .as_ref()
        .and_then(|r| r.clients.as_ref())
        .and_then(|c| c.get("known"))
        .and_then(|v| v.as_u64());
    let errors = body.report.as_ref().and_then(|r| r.errors).or_else(|| {
        body.totals
            .as_ref()
            .and_then(|t| t.get("errors"))
            .and_then(|v| v.as_u64())
    });
    let warnings = body.report.as_ref().and_then(|r| r.warnings).or_else(|| {
        body.totals
            .as_ref()
            .and_then(|t| t.get("warnings"))
            .and_then(|v| v.as_u64())
    });
    log::info!(
        "client diagnostics saved filename={} bytes={} user={} clients={:?} errors={:?} warnings={:?}",
        filename, size, user, client_count, errors, warnings
    );
    Ok(AxumJson(ClientDiagnosticsSummary {
        filename: filename,
        size_bytes: size,
        generated_at: now.to_rfc3339(),
        client_count,
        error_count: errors,
        warning_count: warnings,
        user: Some(user),
    }))
}

async fn list_client_diagnostics(
) -> Result<AxumJson<Vec<ClientDiagnosticsSummary>>, (StatusCode, String)> {
    const MAX_DIAGNOSTIC_ENTRIES: usize = 4096;
    let dir = client_diagnostics_dir();
    let mut entries: Vec<ClientDiagnosticsSummary> = Vec::new();
    let mut scanned_entries = 0usize;
    let read_dir = std::fs::read_dir(&dir).map_err(|_| internal_server_error())?;
    for e in read_dir.flatten() {
        scanned_entries = scanned_entries.saturating_add(1);
        if scanned_entries > MAX_DIAGNOSTIC_ENTRIES {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                "Too many client diagnostic entries".to_string(),
            ));
        }
        let path = e.path();
        if !path.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        if !name.starts_with("client-diag-") || !name.ends_with(".json") {
            continue;
        }
        let meta = match e.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        // Parse file for counts/best-effort metadata.
        let mut client_count = None;
        let mut error_count = None;
        let mut warning_count = None;
        let mut user = None;
        let mut generated_at = String::new();
        if let Ok(bytes) = read_bounded_file(&path, 16 * 1024 * 1024) {
            if let Ok(text) = String::from_utf8(bytes) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(s) = v.get("saved_at").and_then(|x| x.as_str()) {
                    generated_at = s.to_string();
                }
                if let Some(u) = v.get("saved_by").and_then(|x| x.as_str()) {
                    user = Some(u.to_string());
                }
                if let Some(r) = v.get("report").and_then(|x| x.as_object()) {
                    if let Some(c) = r.get("clients").and_then(|x| x.as_object()) {
                        if let Some(n) = c.get("known").and_then(|x| x.as_u64()) {
                            client_count = Some(n);
                        }
                    }
                    if let Some(n) = r.get("errors").and_then(|x| x.as_u64()) {
                        error_count = Some(n);
                    }
                    if let Some(n) = r.get("warnings").and_then(|x| x.as_u64()) {
                        warning_count = Some(n);
                    }
                }
                }
            }
        }
        if generated_at.is_empty() {
            if let Ok(mtime) = meta.modified() {
                let dt: chrono::DateTime<chrono::Utc> = mtime.into();
                generated_at = dt.to_rfc3339();
            }
        }
        entries.push(ClientDiagnosticsSummary {
            filename: name,
            size_bytes: meta.len(),
            generated_at,
            client_count,
            error_count,
            warning_count,
            user,
        });
    }
    entries.sort_by(|a, b| b.generated_at.cmp(&a.generated_at));
    Ok(AxumJson(entries))
}

async fn download_client_diagnostics(
    Path(filename): Path<String>,
) -> Result<
    (
        [(axum::http::HeaderName, axum::http::HeaderValue); 2],
        Vec<u8>,
    ),
    (StatusCode, String),
> {
    let safe = safe_diag_filename(&filename);
    if safe != filename || !safe.starts_with("client-diag-") || !safe.ends_with(".json") {
        return Err((
            StatusCode::BAD_REQUEST,
            "Invalid diagnostics filename".to_string(),
        ));
    }
    let path = client_diagnostics_dir().join(&safe);
    if !path.exists() {
        return Err((
            StatusCode::NOT_FOUND,
            "Diagnostics file not found".to_string(),
        ));
    }
    let bytes = read_bounded_file(&path, 16 * 1024 * 1024).map_err(|error| {
        if error == "file exceeds its bound" {
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                "Diagnostics file is too large".to_string(),
            )
        } else {
            internal_server_error()
        }
    })?;
    use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
    let cd = format!("attachment; filename=\"{}\"", safe);
    let headers = [
        (
            CONTENT_TYPE,
            axum::http::HeaderValue::from_static("application/json"),
        ),
        (
            CONTENT_DISPOSITION,
            axum::http::HeaderValue::from_str(&cd)
                .map_err(|_| internal_server_error())?,
        ),
    ];
    Ok((headers, bytes))
}

// ── Interactive Submissions handlers ────────────────────────────

#[derive(serde::Deserialize)]
struct InteractiveSubmissionPayload {
    #[serde(default)]
    client_id: Option<String>,
    client_address: Option<String>,
    #[serde(alias = "layout_id")]
    interactive_layout_id: Option<String>,
    #[serde(alias = "layout_name")]
    interactive_layout_name: Option<String>,
    /// Field name the editor gave the widget (was silently dropped before).
    #[serde(default, alias = "field_key")]
    field: Option<String>,
    /// Groups every widget of one form submit together.
    #[serde(default)]
    link_id: Option<String>,
    #[serde(default)]
    display_index: Option<i64>,
    widget_id: String,
    widget_type: String,
    widget_label: Option<String>,
    payload: serde_json::Value,
    collected_at: Option<String>,
}

/// Allowed widget types for interactive submissions. Unknown types are rejected with 400.
const ALLOWED_WIDGET_TYPES: &[&str] = &[
    "button",
    "textbox",
    "dropdown",
    "checkbox",
    "checkbox-list",
    "radio",
];

/// Per-field length caps (bytes).
const MAX_WIDGET_ID_LEN: usize = 64;
const MAX_WIDGET_LABEL_LEN: usize = 128;
const MAX_PAGE_ID_LEN: usize = 64;
const MAX_PAGE_NAME_LEN: usize = 128;
const MAX_CLIENT_ID_LEN: usize = 64;

/// Per-payload size caps (bytes). See `interactive-submission-contract` skill.
const MAX_PAYLOAD_BYTES_BUTTON: usize = 4 * 1024;
const MAX_PAYLOAD_BYTES_CHECKBOX_LIST: usize = 8 * 1024;
/// Text answers (textbox may be multi-line) — was 256, which cut real answers.
const MAX_PAYLOAD_BYTES_SMALL: usize = 4 * 1024;
const MAX_CHECKBOX_LIST_ITEMS: usize = 64;
const MAX_CHECKBOX_LIST_ITEM_LEN: usize = 128;

/// Body cap for /api/interactive/submit.
const MAX_INTERACTIVE_BODY_BYTES: u64 = 8 * 1024;

/// Reject control chars (newlines, tabs, escape sequences) and cap length.
fn normalize_field(raw: &str, max: usize) -> Result<String, String> {
    if raw.is_empty() {
        return Ok(String::new());
    }
    if raw.len() > max {
        return Err(format!("field exceeds {} bytes", max));
    }
    if raw.chars().any(|c| c.is_control()) {
        return Err("field contains control characters".to_string());
    }
    Ok(raw.to_string())
}

/// Validate the payload shape for the given widget_type. Returns a canonical
/// JSON-serialized value to store in `payload_json`.
fn validate_payload(widget_type: &str, payload: &serde_json::Value) -> Result<String, String> {
    use serde_json::json;
    let canonical = match widget_type {
        "button" => {
            let obj = payload.as_object().ok_or_else(|| {
                format!(
                    "payload shape mismatch: expected object with 'values'/'acknowledged', got {}",
                    payload_type(payload)
                )
            })?;
            let values = obj.get("values").cloned().unwrap_or_else(|| json!({}));
            if !values.is_object() {
                return Err("payload.values must be an object".to_string());
            }
            let values_str = serde_json::to_string(&values)
                .map_err(|e| format!("payload.values not serializable: {e}"))?;
            if values_str.len() > MAX_PAYLOAD_BYTES_BUTTON {
                return Err(format!(
                    "payload.values exceeds {} bytes",
                    MAX_PAYLOAD_BYTES_BUTTON
                ));
            }
            let acknowledged = obj
                .get("acknowledged")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            json!({ "values": values, "acknowledged": acknowledged })
        }
        "directory-person" => {
            if let Some(s) = payload.as_str() {
                if s.len() > MAX_PAYLOAD_BYTES_SMALL {
                    return Err(format!("payload string exceeds {} bytes", MAX_PAYLOAD_BYTES_SMALL));
                }
                json!(s)
            } else if let Some(obj) = payload.as_object() {
                let name = obj.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
                let email = obj.get("email").and_then(|v| v.as_str()).unwrap_or("").trim();
                if name.is_empty() || name.len() > 200 || name.chars().any(char::is_control) {
                    return Err("directory search box needs a name".into());
                }
                if !email.is_empty() && (email.len() > 254 || email.chars().any(char::is_control)) {
                    return Err("directory search box email is not valid".into());
                }
                if email.is_empty() { json!({"name": name}) } else { json!({"name": name, "email": email}) }
            } else {
                return Err(format!("payload shape mismatch: expected a name for a directory search box, got {}", payload_type(payload)));
            }
        }
        "textbox" | "dropdown" | "radio" => {
            let s = payload.as_str().ok_or_else(|| {
                format!(
                    "payload shape mismatch: expected string for {}, got {}",
                    widget_type,
                    payload_type(payload)
                )
            })?;
            if s.len() > MAX_PAYLOAD_BYTES_SMALL {
                return Err(format!(
                    "payload string exceeds {} bytes",
                    MAX_PAYLOAD_BYTES_SMALL
                ));
            }
            json!(s)
        }
        "checkbox" => {
            let b = payload.as_bool().ok_or_else(|| {
                "payload shape mismatch: expected boolean for checkbox".to_string()
            })?;
            json!(b)
        }
        "checkbox-list" => {
            let arr = payload.as_array().ok_or_else(|| {
                "payload shape mismatch: expected array of strings for checkbox-list".to_string()
            })?;
            if arr.len() > MAX_CHECKBOX_LIST_ITEMS {
                return Err(format!(
                    "checkbox-list exceeds {} items",
                    MAX_CHECKBOX_LIST_ITEMS
                ));
            }
            let mut canonical_items: Vec<&str> = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item
                    .as_str()
                    .ok_or_else(|| "checkbox-list items must be strings".to_string())?;
                if s.len() > MAX_CHECKBOX_LIST_ITEM_LEN {
                    return Err(format!(
                        "checkbox-list item exceeds {} bytes",
                        MAX_CHECKBOX_LIST_ITEM_LEN
                    ));
                }
                canonical_items.push(s);
            }
            let total = canonical_items.iter().map(|s| s.len()).sum::<usize>();
            if total > MAX_PAYLOAD_BYTES_CHECKBOX_LIST {
                return Err(format!(
                    "checkbox-list payload exceeds {} bytes",
                    MAX_PAYLOAD_BYTES_CHECKBOX_LIST
                ));
            }
            json!(canonical_items)
        }
        other => {
            return Err(format!("unknown widget_type for validation: {other}"));
        }
    };
    serde_json::to_string(&canonical)
        .map_err(|e| format!("canonical payload serialization failed: {e}"))
}

fn payload_type(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// Header-wins-or-body client_id resolver. Strips control chars and caps length.
/// Empty strings on either side are treated as missing.
fn resolve_client_id(header_val: Option<&str>, body_val: Option<&str>) -> String {
    let raw = match header_val {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => match body_val {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => return "unknown".to_string(),
        },
    };
    if raw.is_empty() {
        return "unknown".to_string();
    }
    if raw.len() > MAX_CLIENT_ID_LEN {
        return raw.chars().take(MAX_CLIENT_ID_LEN).collect();
    }
    if raw.chars().any(|c| c.is_control()) {
        return raw
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_CLIENT_ID_LEN)
            .collect();
    }
    raw
}

const MAX_COLLECTED_AT_BYTES: usize = 64;

/// Validate `collected_at` is a valid RFC 3339 string, or return the fallback.
fn validate_collected_at(raw: Option<&str>) -> Result<String, String> {
    match raw {
        Some(s) if !s.is_empty() => {
            if s.len() > MAX_COLLECTED_AT_BYTES
                || s.chars().any(|character| character.is_control())
                || chrono::DateTime::parse_from_rfc3339(s).is_err()
            {
                return Err("collected_at is invalid or exceeds its bound".to_string());
            }
            Ok(s.to_string())
        }
        _ => Ok(chrono::Utc::now().to_rfc3339()),
    }
}

const MAX_CLIENT_ADDRESS_LEN: usize = 128;

async fn post_interactive_submission_handler(
    State(repository): State<ClientRepository>,
    Extension(auth): Extension<crate::auth::AuthState>,
    headers: axum::http::HeaderMap,
    AxumJson(payload): AxumJson<InteractiveSubmissionPayload>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    // Body size cap. Axum may have already truncated Content-Length, but the
    // router-wide DefaultBodyLimit is 1 GiB (needed for version-update imports),
    // so we enforce a tighter cap locally.
    if let Some(cl) = headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
    {
        if cl > MAX_INTERACTIVE_BODY_BYTES {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "interactive submission body too large ({} bytes, max {})",
                    cl, MAX_INTERACTIVE_BODY_BYTES
                ),
            ));
        }
    }

    let widget_type = payload.widget_type.trim();
    if widget_type.is_empty() || payload.widget_id.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "widget_id and widget_type are required".to_string(),
        ));
    }
    if !ALLOWED_WIDGET_TYPES.contains(&widget_type) {
        return Err((
            StatusCode::BAD_REQUEST,
            "invalid widget type".to_string(),
        ));
    }

    let widget_id = normalize_field(payload.widget_id.trim(), MAX_WIDGET_ID_LEN)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let widget_label = payload
        .widget_label
        .as_deref()
        .map(|s| normalize_field(s, MAX_WIDGET_LABEL_LEN).map_err(|e| (StatusCode::BAD_REQUEST, e)))
        .transpose()?;
    let interactive_layout_id = payload
        .interactive_layout_id
        .as_deref()
        .map(|s| normalize_field(s, MAX_PAGE_ID_LEN).map_err(|e| (StatusCode::BAD_REQUEST, e)))
        .transpose()?;
    let interactive_layout_name = payload
        .interactive_layout_name
        .as_deref()
        .map(|s| normalize_field(s, MAX_PAGE_NAME_LEN).map_err(|e| (StatusCode::BAD_REQUEST, e)))
        .transpose()?;

    // Header-wins client_id (anti-spoofing when player sends both).
    let client_id = resolve_client_id(
        headers
            .get("x-ripley-client-id")
            .and_then(|v| v.to_str().ok()),
        payload.client_id.as_deref(),
    );
    let client_address = headers
        .get("x-ripley-client-address")
        .and_then(|v| v.to_str().ok())
        .or(payload.client_address.as_deref())
        .map(|s| normalize_field(s, MAX_CLIENT_ADDRESS_LEN).map_err(|e| (StatusCode::BAD_REQUEST, e)))
        .transpose()?;
    let collected_at = validate_collected_at(payload.collected_at.as_deref())
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    // A browser player that holds a capability proves its client id; a bad
    // token is refused. Old players without one still work unless enforcement
    // is switched on (SIGNAGE_LEGACY_SUBMIT_REQUIRE_CAPABILITY=1).
    match headers
        .get("x-screentra-player-capability")
        .and_then(|v| v.to_str().ok())
    {
        Some(token) => {
            if !auth.verify_player_capability(token, &client_id, payload.display_index) {
                return Err((StatusCode::UNAUTHORIZED, "invalid player capability".to_string()));
            }
        }
        None if crate::interactive_data::legacy_submit_requires_capability() => {
            if require_client_or_admin(&repository, &auth, &client_id, &headers).await.is_err() {
                return Err((StatusCode::UNAUTHORIZED, "player capability required".to_string()));
            }
        }
        None => {}
    }
    let field_key = payload
        .field
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| normalize_field(s, MAX_WIDGET_LABEL_LEN).map_err(|e| (StatusCode::BAD_REQUEST, e)))
        .transpose()?;
    let link_id = payload
        .link_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| normalize_field(s, MAX_WIDGET_ID_LEN).map_err(|e| (StatusCode::BAD_REQUEST, e)))
        .transpose()?;

    // Re-serialize the payload through validation; we never trust the client's
    // raw JSON (whitespace normalization + shape enforcement).
    let payload_json = validate_payload(widget_type, &payload.payload)
        .map_err(|_| (StatusCode::BAD_REQUEST, "invalid payload".to_string()))?;

    if let Some(message) = crate::interactive_data::refuse_blank_required_legacy_widget(
        &repository,
        interactive_layout_id.as_deref(),
        &widget_id,
        &payload.payload,
    )
    .await
    {
        return Err((StatusCode::BAD_REQUEST, message));
    }

    let id = repository
        .insert_interactive_submission(
            &client_id,
            client_address.as_deref(),
            interactive_layout_id.as_deref(),
            interactive_layout_name.as_deref(),
            &widget_id,
            widget_type,
            widget_label.as_deref(),
            &payload_json,
            &collected_at,
        )
        .await
        .map_err(|_| internal_server_error())?;
    if field_key.is_some() || link_id.is_some() {
        if let Err(error) = crate::interactive_data::set_legacy_field_meta(&repository, id, field_key.as_deref(), link_id.as_deref()).await {
            log::warn!("could not store field name for interactive submission {id}: {error}");
        }
    }
    Ok(AxumJson(serde_json::json!({
        "id": id,
        "status": "received",
        "google_sync_status": "pending",
    })))
}


#[derive(serde::Deserialize, Default)]
struct InteractiveSubmissionsQuery {
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    page_id: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

fn validate_interactive_submissions_query(
    query: &InteractiveSubmissionsQuery,
) -> Result<(), (StatusCode, String)> {
    for value in [query.client_id.as_deref(), query.page_id.as_deref()]
        .into_iter()
        .flatten()
    {
        if value.trim().is_empty() || value.len() > MAX_CLIENT_ID_LEN || value.chars().any(|c| c.is_control()) {
            return Err((StatusCode::BAD_REQUEST, "invalid interactive submission filter".to_string()));
        }
    }
    if query
        .status
        .as_deref()
        .is_some_and(|status| !matches!(status, "pending" | "success" | "failed" | "skipped"))
    {
        return Err((StatusCode::BAD_REQUEST, "invalid interactive submission status".to_string()));
    }
    Ok(())
}

async fn get_interactive_submissions_handler(
    State(repository): State<ClientRepository>,
    Query(q): Query<InteractiveSubmissionsQuery>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_interactive_submissions_query(&q)?;
    let limit = q.limit.unwrap_or(500).clamp(1, 5000);
    let submissions = repository
        .list_interactive_submissions(
            limit,
            q.client_id.as_deref(),
            q.page_id.as_deref(),
            q.status.as_deref(),
        )
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(serde_json::json!({
        "submissions": submissions,
        "count": submissions.len(),
    })))
}

async fn get_interactive_submissions_stats_handler(
    State(repository): State<ClientRepository>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    let total = repository
        .count_interactive_submissions(None)
        .await
        .map_err(|_| internal_server_error())?;
    let pending = repository
        .count_interactive_submissions(Some("pending"))
        .await
        .map_err(|_| internal_server_error())?;
    let success = repository
        .count_interactive_submissions(Some("success"))
        .await
        .map_err(|_| internal_server_error())?;
    let failed = repository
        .count_interactive_submissions(Some("failed"))
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(serde_json::json!({
        "total": total,
        "pending": pending,
        "success": success,
        "failed": failed,
    })))
}

async fn export_interactive_submissions_csv_handler(
    State(repository): State<ClientRepository>,
    Query(q): Query<InteractiveSubmissionsQuery>,
) -> Result<
    (
        [(axum::http::header::HeaderName, axum::http::HeaderValue); 2],
        Vec<u8>,
    ),
    (StatusCode, String),
> {
    validate_interactive_submissions_query(&q)?;
    let limit = q.limit.unwrap_or(10_000).clamp(1, 10_000);
    let submissions = repository
        .list_interactive_submissions(
            limit,
            q.client_id.as_deref(),
            q.page_id.as_deref(),
            q.status.as_deref(),
        )
        .await
        .map_err(|_| internal_server_error())?;

    // Build CSV with a header row
    let mut csv = String::new();
    csv.push_str("id,collected_at,received_at,client_id,client_address,interactive_layout_id,interactive_layout_name,widget_id,widget_type,widget_label,payload,google_sync_status,google_sync_message,google_synced_at,google_sheet_id\n");
    for s in &submissions {
        let cells = [
            s["id"].to_string(),
            s["collected_at"].as_str().unwrap_or("").to_string(),
            s["received_at"].as_str().unwrap_or("").to_string(),
            csv_escape(s["client_id"].as_str().unwrap_or("")),
            csv_escape(s["client_address"].as_str().unwrap_or("")),
            csv_escape(s["interactive_layout_id"].as_str().unwrap_or("")),
            csv_escape(s["interactive_layout_name"].as_str().unwrap_or("")),
            csv_escape(s["widget_id"].as_str().unwrap_or("")),
            csv_escape(s["widget_type"].as_str().unwrap_or("")),
            csv_escape(s["widget_label"].as_str().unwrap_or("")),
            csv_escape(s["payload_json"].as_str().unwrap_or("")),
            csv_escape(s["google_sync_status"].as_str().unwrap_or("")),
            csv_escape(s["google_sync_message"].as_str().unwrap_or("")),
            csv_escape(s["google_synced_at"].as_str().unwrap_or("")),
            csv_escape(s["google_sheet_id"].as_str().unwrap_or("")),
        ];
        csv.push_str(&cells.join(","));
        csv.push_str("\n");
    }

    use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
    let cd = format!(
        "attachment; filename=\"interactive-submissions-{}.csv\"",
        chrono::Utc::now().format("%Y%m%d-%H%M%S")
    );
    let headers = [
        (
            CONTENT_TYPE,
            axum::http::HeaderValue::from_static("text/csv; charset=utf-8"),
        ),
        (
            CONTENT_DISPOSITION,
            axum::http::HeaderValue::from_str(&cd)
                .map_err(|_| internal_server_error())?,
        ),
    ];
    Ok((headers, csv.into_bytes()))
}

/// Formula-safe CSV cell (a cell starting with = + - @ is prefixed with ').
fn csv_escape(s: &str) -> String {
    crate::interactive_data::csv_cell(s)
}

#[derive(serde::Deserialize)]
struct DeleteInteractiveSubmissionsPayload {
    ids: Vec<i64>,
}

const MAX_MUTATION_IDS: usize = 10_000;

fn validate_mutation_id_count<T>(ids: &[T], error_message: &str) -> Result<(), (StatusCode, String)> {
    if ids.len() > MAX_MUTATION_IDS {
        return Err((StatusCode::BAD_REQUEST, error_message.to_string()));
    }
    Ok(())
}

fn validate_interactive_submission_ids(ids: &[i64]) -> Result<(), (StatusCode, String)> {
    validate_mutation_id_count(ids, "too many interactive submission ids")?;
    if ids.iter().any(|id| *id <= 0) {
        return Err((StatusCode::BAD_REQUEST, "invalid interactive submission id".to_string()));
    }
    Ok(())
}

async fn delete_interactive_submissions_handler(
    State(repository): State<ClientRepository>,
    AxumJson(payload): AxumJson<DeleteInteractiveSubmissionsPayload>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_interactive_submission_ids(&payload.ids)?;
    let n = repository
        .delete_interactive_submissions(&payload.ids)
        .await
        .map_err(|_| internal_server_error())?;
    Ok(AxumJson(serde_json::json!({"deleted": n})))
}

#[derive(serde::Deserialize, Default)]
struct SyncToGooglePayload {
    #[serde(default)]
    ids: Option<Vec<i64>>,
    #[serde(default)]
    layout_id: Option<String>,
    #[serde(default = "default_sync_action")]
    action: String, // "sync_all_pending" | "sync_pending_for_layout" | "sync_specific"
    #[serde(default)]
    spreadsheet_id: Option<String>,
}

fn default_sync_action() -> String {
    "sync_all_pending".to_string()
}

const MAX_SYNC_SPREADSHEET_ID_BYTES: usize = 256;

fn validate_sync_to_google_payload(payload: &SyncToGooglePayload) -> Result<(), (StatusCode, String)> {
    if !matches!(
        payload.action.as_str(),
        "sync_all_pending" | "sync_pending_for_layout" | "sync_specific"
    ) {
        return Err((StatusCode::BAD_REQUEST, "Invalid sync action".to_string()));
    }
    if payload
        .layout_id
        .as_deref()
        .is_some_and(|layout_id| layout_id.trim().is_empty() || layout_id.len() > 256)
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid layout identifier".to_string()));
    }
    if payload
        .spreadsheet_id
        .as_deref()
        .is_some_and(|spreadsheet_id| spreadsheet_id.trim().is_empty() || spreadsheet_id.len() > MAX_SYNC_SPREADSHEET_ID_BYTES)
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid spreadsheet identifier".to_string()));
    }
    Ok(())
}

async fn sync_interactive_submissions_to_google_handler(
    State(repository): State<ClientRepository>,
    AxumJson(payload): AxumJson<SyncToGooglePayload>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_sync_to_google_payload(&payload)?;
    // Resolve which submission IDs to sync.
    if let Some(specific) = payload.ids.as_deref() {
        validate_interactive_submission_ids(specific)?;
    }
    let ids: Vec<i64> = if let Some(specific) = payload.ids.clone() {
        specific
    } else {
        match payload.action.as_str() {
            "sync_pending_for_layout" => {
                if let Some(layout_id) = payload.layout_id.as_deref() {
                    // 'skipped' rows (Google was not configured then) are retried too.
                    let mut ids = Vec::new();
                    for status in ["pending", "skipped"] {
                        let rows = repository
                            .list_interactive_submissions(5000, None, Some(layout_id), Some(status))
                            .await
                            .map_err(|_| internal_server_error())?;
                        ids.extend(rows.iter().filter_map(|v| v["id"].as_i64()));
                    }
                    ids.truncate(5000);
                    ids
                } else {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "layout_id required for sync_pending_for_layout".to_string(),
                    ));
                }
            }
            _ => {
                // sync_all_pending
                let mut ids = Vec::new();
                for status in ["pending", "skipped"] {
                    let rows = repository
                        .list_interactive_submissions(5000, None, None, Some(status))
                        .await
                        .map_err(|_| internal_server_error())?;
                    ids.extend(rows.iter().filter_map(|v| v["id"].as_i64()));
                }
                ids.truncate(5000);
                ids
            }
        }
    };
    validate_interactive_submission_ids(&ids)?;

    if ids.is_empty() {
        return Ok(AxumJson(serde_json::json!({
            "synced": 0,
            "message": "No pending submissions to sync.",
        })));
    }

    // If Google is not configured, mark them as "skipped" and return a friendly response.
    let google_configured = std::env::var("SIGNAGE_GOOGLE_SHEETS_SA_KEY").is_ok()
        || std::env::var("SIGNAGE_GOOGLE_SHEETS_DEFAULT_ID").is_ok();
    let spreadsheet_id = payload
        .spreadsheet_id
        .clone()
        .or_else(|| std::env::var("SIGNAGE_GOOGLE_SHEETS_DEFAULT_ID").ok());
    if spreadsheet_id
        .as_deref()
        .is_some_and(|value| value.trim().is_empty() || value.len() > MAX_SYNC_SPREADSHEET_ID_BYTES)
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid spreadsheet identifier".to_string()));
    }

    if !google_configured {
        let n = repository
            .update_interactive_submission_sync_status(
                &ids,
                "skipped",
                Some(
                    "Google Workspace not configured on server (set SIGNAGE_GOOGLE_SHEETS_SA_KEY)",
                ),
                None,
            )
            .await
            .map_err(|_| internal_server_error())?;
        return Ok(AxumJson(serde_json::json!({
            "synced": n,
            "google_configured": false,
            "message": "Google Workspace is not configured on the server. Submissions were marked as 'skipped' and remain available locally. Export to CSV or configure Google in System settings.",
        })));
    }

    // Best-effort: push rows to Google Sheets via the configured service account.
    let push_result = push_submissions_to_google_sheets(&ids, &repository, spreadsheet_id.as_deref()).await;

    match push_result {
        Ok(sheet_id) => {
            let n = repository
                .update_interactive_submission_sync_status(
                    &ids,
                    "success",
                    Some("Pushed to Google Sheets"),
                    sheet_id.as_deref(),
                )
                .await
                .map_err(|_| internal_server_error())?;
            Ok(AxumJson(serde_json::json!({
                "synced": n,
                "google_configured": true,
                "spreadsheet_id": sheet_id,
                "message": format!("Pushed {} submission(s) to Google Sheets.", n),
            })))
        }
        Err((status, msg)) => {
            let n = repository
                .update_interactive_submission_sync_status(
                    &ids,
                    "failed",
                    Some(&msg),
                    spreadsheet_id.as_deref(),
                )
                .await
                .map_err(|_| internal_server_error())?;
            Ok(AxumJson(serde_json::json!({
                "synced": n,
                "google_configured": true,
                "spreadsheet_id": spreadsheet_id,
                "status_code": status.as_u16(),
                "message": msg,
            })))
        }
    }
}

async fn push_submissions_to_google_sheets(
    ids: &[i64],
    repository: &ClientRepository,
    spreadsheet_id: Option<&str>,
) -> Result<Option<String>, (StatusCode, String)> {
    // Fetch the submissions from the repository.
    let all = repository
        .list_interactive_submissions(5000, None, None, None)
        .await
        .map_err(|_| internal_server_error())?;
    let rows: Vec<serde_json::Value> = all
        .into_iter()
        .filter(|v| {
            v["id"]
                .as_i64()
                .map(|id| ids.contains(&id))
                .unwrap_or(false)
        })
        .collect();

    if rows.is_empty() {
        return Ok(spreadsheet_id.map(|s| s.to_string()));
    }

    // Build a CSV blob in-memory and hand it to the configured python helper
    // `tools/google-sheets-push.py`. The helper expects:
    //   argv[1]: spreadsheet_id
    //   stdin: CSV data
    // and prints "OK <sheet_id>" on success, otherwise a message starting with "ERR".
    let mut csv = String::new();
    csv.push_str("id,collected_at,client_id,interactive_layout_name,widget_type,widget_label,payload,google_sync_status\n");
    for r in &rows {
        let line = [
            r["id"].to_string(),
            csv_escape(r["collected_at"].as_str().unwrap_or("")),
            csv_escape(r["client_id"].as_str().unwrap_or("")),
            csv_escape(r["interactive_layout_name"].as_str().unwrap_or("")),
            csv_escape(r["widget_type"].as_str().unwrap_or("")),
            csv_escape(r["widget_label"].as_str().unwrap_or("")),
            csv_escape(r["payload_json"].as_str().unwrap_or("")),
            csv_escape(r["google_sync_status"].as_str().unwrap_or("")),
        ]
        .join(",");
        csv.push_str(&line);
        csv.push_str("\n");
    }

    let script = std::path::PathBuf::from(crate::version::install_dir_for_static())
        .join("tools/google-sheets-push.py");
    if !script.exists() {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "Google Sheets push helper (tools/google-sheets-push.py) is missing".to_string(),
        ));
    }
    let sheet_arg = match spreadsheet_id {
        Some(s) => s.to_string(),
        None => {
            return Err((
                StatusCode::BAD_REQUEST,
                "spreadsheet_id is required (set SIGNAGE_GOOGLE_SHEETS_DEFAULT_ID or pass spreadsheet_id)".to_string(),
            ));
        }
    };

    let mut command = tokio::process::Command::new("python3");
    command
        .arg(&script)
        .arg(&sheet_arg)
        .current_dir(crate::version::install_dir_for_static());
    let output = bounded_async_command_output(
        command,
        csv.into_bytes(),
        64 * 1024,
        Duration::from_secs(30),
    )
    .await
    .map_err(|_| (StatusCode::BAD_GATEWAY, "Google Sheets push failed".to_string()))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if output.status.success() && stdout.starts_with("OK") {
        let sheet_id = stdout
            .split_whitespace()
            .nth(1)
            .map(|s| s.to_string())
            .or(Some(sheet_arg));
        Ok(sheet_id)
    } else {
        log::error!("Google Sheets push helper failed");
        Err((
            StatusCode::BAD_GATEWAY,
            "Google Sheets push failed".to_string(),
        ))
    }
}

// ─── Virtual client handlers ────────────────────────────────────────────────

fn validate_virtual_client_name(name: &str) -> Result<(), (StatusCode, String)> {
    if name.trim().is_empty() || name.len() > 256 || name.chars().any(|character| character.is_control()) {
        return Err((StatusCode::BAD_REQUEST, "invalid virtual client name".to_string()));
    }
    Ok(())
}

async fn create_virtual_client(
    State(repository): State<ClientRepository>,
    Json(req): Json<CreateVirtualClientRequest>,
) -> Result<AxumJson<VirtualClientResponse>, (StatusCode, String)> {
    let id = Uuid::new_v4().to_string();
    let name = req
        .name
        .unwrap_or_else(|| "Virtual Client".to_string());
    validate_virtual_client_name(&name)?;
    repository
        .create_virtual_client(&id, &name)
        .await
        .map_err(|_| internal_server_error())?;
    let url = format!("/player.html?client_id={}", id);
    Ok(AxumJson(VirtualClientResponse { id, name, url }))
}

async fn get_virtual_client(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<AxumJson<VirtualClientResponse>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    let (name, is_virtual) = repository
        .get_virtual_client(&id)
        .await
        .map_err(|_| internal_server_error())?
        .ok_or((StatusCode::NOT_FOUND, "Virtual client not found".to_string()))?;
    if !is_virtual {
        return Err((StatusCode::NOT_FOUND, "Not a virtual client".to_string()));
    }
    let url = format!("/player.html?client_id={}", id);
    Ok(AxumJson(VirtualClientResponse {
        id,
        name,
        url,
    }))
}

async fn update_virtual_client(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    Json(req): Json<CreateVirtualClientRequest>,
) -> Result<AxumJson<VirtualClientResponse>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    let is_virtual = repository
        .is_virtual_client(&id)
        .await
        .map_err(|_| internal_server_error())?;
    if !is_virtual {
        return Err((StatusCode::NOT_FOUND, "Not a virtual client".to_string()));
    }
    let name = req
        .name
        .unwrap_or_else(|| "Virtual Client".to_string());
    validate_virtual_client_name(&name)?;
    repository
        .update_virtual_client_name(&id, &name)
        .await
        .map_err(|_| internal_server_error())?;
    let url = format!("/player.html?client_id={}", id);
    Ok(AxumJson(VirtualClientResponse {
        id,
        name,
        url,
    }))
}

async fn set_virtual_client_layout(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    Json(req): Json<SetVirtualClientLayoutRequest>,
) -> Result<AxumJson<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    validate_optional_layout_id(req.layout_id.as_deref())?;
    reject_label_layout_id(&repository, req.layout_id.as_deref()).await?;
    let is_virtual = repository
        .is_virtual_client(&id)
        .await
        .map_err(|_| internal_server_error())?;
    if !is_virtual {
        return Err((StatusCode::NOT_FOUND, "Not a virtual client".to_string()));
    }
    let layout_id = req.layout_id.clone().unwrap_or_default();
    let updated = repository
        .set_virtual_client_layout(&id, &layout_id)
        .await
        .map_err(|_| internal_server_error())?;
    if updated == 0 {
        return Err((StatusCode::NOT_FOUND, "Virtual client not found".to_string()));
    }
    crate::pg_notify::invalidate_client(&id).await;
    Ok(AxumJson(serde_json::json!({
        "client_id": id,
        "assigned_layout_id": req.layout_id,
    })))
}

#[cfg(test)]
mod label_layout_list_tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use ring::rand::SecureRandom;
    use serde_json::{json, Value};
    use tower::ServiceExt;

    fn pin_test_auth() {
        static PATH: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        let path = PATH.get_or_init(|| {
            let path = std::env::temp_dir().join(format!(
                "screentra-label-list-signing-{}.key",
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

    async fn session(repo: &ClientRepository, username: &str, role: &str) -> String {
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
            .oneshot(req.body(Body::from(body.unwrap_or("").to_string())).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        let text = String::from_utf8_lossy(&bytes).to_string();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value, text)
    }

    fn sample_layout(id: &str, name: &str, kind: &str, updated_at: &str) -> Layout {
        Layout {
            id: id.into(),
            name: name.into(),
            widgets: vec![],
            interactive: false,
            canvas_orientation: "landscape".into(),
            folder_id: None,
            page_type: "single".into(),
            timing_mode: "global".into(),
            duration: 15,
            shuffle: false,
            items: vec![],
            created_at: updated_at.into(),
            updated_at: updated_at.into(),
            data_capture: None,
            interactive_theme: None,
            kind: kind.into(),
            publish_at: None,
            expires_at: None,
        }
    }

    fn layout_ids(value: &Value) -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item.get("id").and_then(Value::as_str).map(str::to_string))
            .collect()
    }

    #[tokio::test]
    async fn layouts_list_hides_labels_unless_opted_in() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        let now = chrono::Utc::now();
        repo.save_layout(&sample_layout(
            "layout-signage",
            "Lobby Board",
            "signage",
            &(now - chrono::Duration::minutes(5)).to_rfc3339(),
        ))
        .await
        .unwrap();
        repo.save_layout(&sample_layout(
            "label-ql800",
            "QL-800 Test Label",
            "label",
            &now.to_rfc3339(),
        ))
        .await
        .unwrap();

        let token = session(&repo, "label-list-admin", "admin").await;
        let app = router(state);

        let (status, listed, _) = http(&app, "GET", "/api/layouts", Some(&token), None).await;
        assert_eq!(status, StatusCode::OK);
        let ids = layout_ids(&listed);
        assert!(ids.contains(&"layout-signage".into()), "{listed}");
        assert!(!ids.contains(&"label-ql800".into()), "{listed}");

        let (status, listed, _) = http(
            &app,
            "GET",
            "/api/layouts?include_labels=1",
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let ids = layout_ids(&listed);
        assert!(ids.contains(&"layout-signage".into()), "{listed}");
        assert!(ids.contains(&"label-ql800".into()), "{listed}");
        assert_eq!(ids.first().map(String::as_str), Some("label-ql800"));
    }

    #[tokio::test]
    async fn labels_cannot_be_assigned_or_scheduled() {
        let _env = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        let stamp = chrono::Utc::now().to_rfc3339();
        repo.save_layout(&sample_layout(
            "layout-signage",
            "Lobby Board",
            "signage",
            &stamp,
        ))
        .await
        .unwrap();
        repo.save_layout(&sample_layout(
            "label-ql800",
            "QL-800 Test Label",
            "label",
            &stamp,
        ))
        .await
        .unwrap();

        let token = session(&repo, "label-assign-admin", "admin").await;
        let app = router(state);

        let (status, _, body) = http(
            &app,
            "PUT",
            "/api/clients/kiosk-label/assignment",
            Some(&token),
            Some(r#"{"layout_id":"label-ql800"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("Label templates cannot be assigned"), "{body}");

        let schedule = json!({
            "id": "sched-label",
            "display": "HDMI-A-1",
            "layout_id": "label-ql800",
            "day_of_week": 127,
            "start_time": "08:00",
            "end_time": "17:00",
            "created_at": stamp,
            "action": "switch_layout"
        });
        let (status, _, body) = http(
            &app,
            "POST",
            "/api/schedules",
            Some(&token),
            Some(&schedule.to_string()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("Label templates cannot be assigned"), "{body}");

        let set = json!({
            "id": "set-label",
            "name": "Label set",
            "shuffle": false,
            "dwell_secs": 15,
            "items": [{"layout_id": "label-ql800", "position": 0}]
        });
        let (status, _, body) = http(
            &app,
            "POST",
            "/api/layout-sets",
            Some(&token),
            Some(&set.to_string()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
}


