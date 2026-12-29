//! Shared Postgres-backed key/value and document state.
//!
//! New features and add-on host state should use this module instead of writing
//! JSON files under `$SIGNAGE_DATA_DIR`. The first document table moved here is
//! `client_addon_status` (migration `0030_client_addon_status`). Namespaced
//! add-on key/value rows stay in the existing `addon_storage` table.
//!
//! ## Durable state
//!
//! Covered by `pg_dump` (and therefore by the existing full backup):
//! - core layout, client, schedule, session, and add-on tables
//! - `addon_storage`
//! - `client_addon_status`
//! - `server_runtime_state` (read-only maintenance, check-in policy, and later host flags)
//!
//! Kept on disk by design and covered by the existing full backup archive
//! (`pg_dump` plus the install dir plus the data dir). These are **not** moved
//! into Postgres:
//! - signed add-on packages: `addons-v2/`, `addons/`
//! - secrets and keys: `addon-secrets/`, `signing.key`, `google-directory.key`,
//!   `emergency-webhook.key`,
//!   `esign/google-service-account.json`
//! - `esign/pdfs`, `certs`, and media (`uploads/`, `trash/`)
//!
//! ## In-memory state on a promoted standby
//!
//! `NUDGE_REGISTRY` (`observed_layouts` and last-nudge times) and client
//! screenshots stay in process memory. A promoted standby starts without them.
//! Screenshots are re-sent by clients. Nudge observations refill on the next
//! heartbeat. Add-on gateway caches, the channel bus, and similar TTL caches
//! likewise refill from live traffic.
//!
//! Host-wide runtime flags, including read-only maintenance and the player
//! check-in policy (`checkin_policy`), live in `server_runtime_state`
//! (migration `0031_server_runtime_state`) and are reached through this API
//! rather than files on disk.

use crate::addons::{
    parse_legacy_client_status_file, validate_addon_storage_key, validate_addon_storage_namespace,
    validate_addon_storage_value, MAX_CLIENT_STATUS_BYTES,
};
use crate::postgres::PostgresStore;
use crate::storage::signage_data_dir;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const STATUS_DIR_NAME: &str = "addon-client-status";
const MIGRATED_SUFFIX: &str = ".migrated";
const MAX_IMPORT_ENTRIES: usize = 10_000;

#[derive(Clone)]
pub struct StateStore {
    db: Arc<PostgresStore>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientAddonStatusRow {
    pub client_id: String,
    pub report_json: String,
    pub updated_at: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ClientAddonStatusImportReport {
    pub imported: usize,
    pub skipped_existing: usize,
    pub skipped_malformed: usize,
    pub renamed: usize,
}

impl StateStore {
    pub fn new(db: Arc<PostgresStore>) -> Self {
        Self { db }
    }

    /// Namespaced add-on key/value write (`addon_storage`).
    pub async fn put_kv(
        &self,
        namespace: &str,
        key: &str,
        value_json: &str,
        updated_at: &str,
    ) -> Result<(), String> {
        validate_addon_storage_namespace(namespace)?;
        validate_addon_storage_key(key)?;
        validate_addon_storage_value(value_json)?;
        self.db
            .set_addon_storage(namespace, key, value_json, updated_at)
            .await
    }

    /// Namespaced add-on key/value read (`addon_storage`).
    pub async fn get_kv(&self, namespace: &str, key: &str) -> Result<Option<String>, String> {
        self.db.get_addon_storage(namespace, key).await
    }

    pub async fn delete_kv(&self, namespace: &str, key: &str) -> Result<bool, String> {
        self.db.delete_addon_storage(namespace, key).await
    }

    pub async fn list_kv(&self, namespace: &str) -> Result<Vec<(String, String, String)>, String> {
        self.db.list_addon_storage(namespace).await
    }

    pub async fn put_client_addon_status(
        &self,
        client_id: &str,
        report_json: &str,
        updated_at: &str,
    ) -> Result<(), String> {
        self.db
            .put_client_addon_status(client_id, report_json, updated_at)
            .await
    }

    pub async fn get_client_addon_status(
        &self,
        client_id: &str,
    ) -> Result<Option<(String, String)>, String> {
        self.db.get_client_addon_status(client_id).await
    }

    pub async fn list_client_addon_status(&self) -> Result<Vec<ClientAddonStatusRow>, String> {
        Ok(self
            .db
            .list_client_addon_status()
            .await?
            .into_iter()
            .map(
                |(client_id, report_json, updated_at)| ClientAddonStatusRow {
                    client_id,
                    report_json,
                    updated_at,
                },
            )
            .collect())
    }

    pub async fn delete_client_addon_status(&self, client_id: &str) -> Result<bool, String> {
        self.db.delete_client_addon_status(client_id).await
    }

    /// Host-wide key/value write (`server_runtime_state`).
    pub async fn put_runtime_state(
        &self,
        key: &str,
        value_json: &str,
        updated_at: &str,
    ) -> Result<(), String> {
        self.db
            .put_server_runtime_state(key, value_json, updated_at)
            .await
    }

    /// Host-wide key/value read (`server_runtime_state`).
    pub async fn get_runtime_state(&self, key: &str) -> Result<Option<(String, String)>, String> {
        self.db.get_server_runtime_state(key).await
    }

    /// Import leftover `addon-client-status/*.json` files into Postgres.
    /// Existing rows are kept. Imported files are renamed with a `.migrated`
    /// suffix so a rollback to a file-reading release can still find them.
    /// Malformed files are skipped and left in place. Startup never fails
    /// because of a bad status file.
    pub async fn import_legacy_client_addon_status(
        &self,
    ) -> Result<ClientAddonStatusImportReport, String> {
        let mut report = ClientAddonStatusImportReport::default();
        for dir in legacy_status_dirs() {
            self.import_legacy_client_addon_status_dir(&dir, &mut report)
                .await?;
        }
        if report.imported > 0 || report.skipped_existing > 0 || report.skipped_malformed > 0 {
            log::info!(
                "client addon status import: imported={} kept_existing={} skipped_malformed={} renamed={}",
                report.imported,
                report.skipped_existing,
                report.skipped_malformed,
                report.renamed
            );
        }
        Ok(report)
    }

    pub(crate) async fn import_legacy_client_addon_status_dir(
        &self,
        dir: &Path,
        report: &mut ClientAddonStatusImportReport,
    ) -> Result<(), String> {
        let metadata = match fs::symlink_metadata(dir) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                log::warn!(
                    "client addon status import: cannot read {}: {error}",
                    dir.display()
                );
                return Ok(());
            }
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            log::warn!(
                "client addon status import: skipping invalid directory {}",
                dir.display()
            );
            report.skipped_malformed += 1;
            return Ok(());
        }

        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) => {
                log::warn!(
                    "client addon status import: cannot list {}: {error}",
                    dir.display()
                );
                return Ok(());
            }
        };

        let mut scanned = 0usize;
        for entry in entries {
            scanned = scanned.saturating_add(1);
            if scanned > MAX_IMPORT_ENTRIES {
                log::warn!(
                    "client addon status import: stopped after {MAX_IMPORT_ENTRIES} entries in {}",
                    dir.display()
                );
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    log::warn!("client addon status import: directory entry error: {error}");
                    report.skipped_malformed += 1;
                    continue;
                }
            };
            let path = entry.path();
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                report.skipped_malformed += 1;
                continue;
            };
            if file_name.ends_with(MIGRATED_SUFFIX) || !file_name.ends_with(".json") {
                continue;
            }
            match self.import_one_legacy_status_file(&path, file_name).await {
                Ok(ImportOne::Imported) => {
                    report.imported += 1;
                    if rename_imported_status_file(&path) {
                        report.renamed += 1;
                    }
                }
                Ok(ImportOne::KeptExisting) => {
                    report.skipped_existing += 1;
                    if rename_imported_status_file(&path) {
                        report.renamed += 1;
                    }
                }
                Ok(ImportOne::SkippedMalformed) => {
                    report.skipped_malformed += 1;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    async fn import_one_legacy_status_file(
        &self,
        path: &Path,
        file_name: &str,
    ) -> Result<ImportOne, String> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) => {
                log::warn!(
                    "client addon status import: cannot stat {}: {error}",
                    path.display()
                );
                return Ok(ImportOne::SkippedMalformed);
            }
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            log::warn!(
                "client addon status import: skipping non-file {}",
                path.display()
            );
            return Ok(ImportOne::SkippedMalformed);
        }
        if metadata.len() > MAX_CLIENT_STATUS_BYTES as u64 {
            log::warn!(
                "client addon status import: skipping oversized file {}",
                path.display()
            );
            return Ok(ImportOne::SkippedMalformed);
        }
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) => {
                log::warn!(
                    "client addon status import: cannot read {}: {error}",
                    path.display()
                );
                return Ok(ImportOne::SkippedMalformed);
            }
        };
        let (client_id, report_json, updated_at) =
            match parse_legacy_client_status_file(&bytes, Some(file_name)) {
                Ok(parsed) => parsed,
                Err(error) => {
                    log::warn!(
                        "client addon status import: skipping malformed {}: {error}",
                        path.display()
                    );
                    return Ok(ImportOne::SkippedMalformed);
                }
            };
        if self.get_client_addon_status(&client_id).await?.is_some() {
            return Ok(ImportOne::KeptExisting);
        }
        let inserted = self
            .db
            .insert_client_addon_status_if_absent(&client_id, &report_json, &updated_at)
            .await?;
        if inserted {
            Ok(ImportOne::Imported)
        } else {
            Ok(ImportOne::KeptExisting)
        }
    }
}

enum ImportOne {
    Imported,
    KeptExisting,
    SkippedMalformed,
}

fn rename_imported_status_file(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let dest = path.with_file_name(format!("{file_name}{MIGRATED_SUFFIX}"));
    if dest.exists() {
        log::warn!(
            "client addon status import: {} already exists; leaving {}",
            dest.display(),
            path.display()
        );
        return false;
    }
    match fs::rename(path, &dest) {
        Ok(()) => true,
        Err(error) => {
            log::warn!(
                "client addon status import: failed to rename {} to {}: {error}",
                path.display(),
                dest.display()
            );
            false
        }
    }
}

fn legacy_status_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![signage_data_dir().join(STATUS_DIR_NAME)];
    if let Ok(cwd) = std::env::current_dir() {
        let legacy = cwd.join(STATUS_DIR_NAME);
        if !dirs.iter().any(|dir| dir == &legacy) {
            dirs.push(legacy);
        }
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addons::{
        client_status_file_name, load_client_status, save_client_status, ClientAddonStatus,
        ClientAddonStatusReport,
    };
    use sha2::{Digest, Sha256};
    use std::sync::Mutex;

    fn sample_report(state: &str) -> ClientAddonStatusReport {
        ClientAddonStatusReport {
            at: Some("2026-10-15T12:00:00Z".to_string()),
            addons: vec![ClientAddonStatus {
                id: "example.weather".to_string(),
                version: Some("1.0.0".to_string()),
                state: state.to_string(),
                entrypoint: Some("client/index.js".to_string()),
                error: None,
            }],
            capabilities: Vec::new(),
            services: Vec::new(),
            error: None,
        }
    }

    fn write_legacy_status(dir: &Path, client_id: &str, received_at: &str, state: &str) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(client_status_file_name(client_id).unwrap());
        let payload = serde_json::json!({
            "client_id": client_id,
            "received_at": received_at,
            "report": sample_report(state),
        });
        fs::write(&path, serde_json::to_vec_pretty(&payload).unwrap()).unwrap();
        path
    }

    #[tokio::test]
    async fn migration_0030_creates_client_addon_status() {
        let store = crate::test_db::store().await;
        let exists: bool = store
            .db()
            .await
            .unwrap()
            .query_one(
                "SELECT EXISTS (
                    SELECT 1 FROM information_schema.tables
                    WHERE table_schema = current_schema() AND table_name = 'client_addon_status'
                 )",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert!(exists, "client_addon_status table missing");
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
            .any(|version| version == "0030_client_addon_status"));
    }

    #[tokio::test]
    async fn state_store_client_addon_status_crud_and_kv_round_trip() {
        let db = crate::test_db::store().await;
        let store = StateStore::new(db);
        store
            .put_kv(
                "example.weather",
                "settings",
                "{\"units\":\"metric\"}",
                "2026-10-15T00:00:00Z",
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .get_kv("example.weather", "settings")
                .await
                .unwrap()
                .as_deref(),
            Some("{\"units\":\"metric\"}")
        );
        let listed = store.list_kv("example.weather").await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].0, "settings");
        assert!(store
            .delete_kv("example.weather", "settings")
            .await
            .unwrap());

        save_client_status(&store, "client-1", sample_report("verified"))
            .await
            .unwrap();
        let loaded = load_client_status(&store, "client-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded["client_id"], "client-1");
        assert_eq!(loaded["report"]["addons"][0]["state"], "verified");
        let rows = store.list_client_addon_status().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].client_id, "client-1");

        save_client_status(&store, "client-1", sample_report("verified_cached"))
            .await
            .unwrap();
        let updated = load_client_status(&store, "client-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated["report"]["addons"][0]["state"], "verified_cached");
        assert!(store.delete_client_addon_status("client-1").await.unwrap());
        assert!(load_client_status(&store, "client-1")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn startup_import_renames_files_and_is_idempotent() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let root = std::env::temp_dir().join(format!(
            "screentra-client-status-import-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let data_root = root.join("data");
        let status_dir = data_root.join(STATUS_DIR_NAME);
        let old_data_root = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_root);
        }

        let original =
            write_legacy_status(&status_dir, "client-1", "2026-10-15T12:00:00Z", "verified");
        fs::write(status_dir.join("broken.json"), b"{not-json").unwrap();
        fs::write(
            status_dir.join(format!("{:x}.json", Sha256::digest(b"client-mismatch"))),
            serde_json::to_vec(&serde_json::json!({
                "client_id": "other-client",
                "received_at": "2026-10-15T12:00:00Z",
                "report": sample_report("verified"),
            }))
            .unwrap(),
        )
        .unwrap();

        let store = StateStore::new(crate::test_db::store().await);
        store
            .put_client_addon_status(
                "client-kept",
                &serde_json::to_string(&serde_json::json!({
                    "client_id": "client-kept",
                    "received_at": "2026-12-01T00:00:00Z",
                    "report": sample_report("verified_cached"),
                }))
                .unwrap(),
                "2026-12-01T00:00:00Z",
            )
            .await
            .unwrap();
        write_legacy_status(
            &status_dir,
            "client-kept",
            "2026-10-01T00:00:00Z",
            "verified",
        );

        let first = store.import_legacy_client_addon_status().await.unwrap();
        assert_eq!(first.imported, 1);
        assert_eq!(first.skipped_existing, 1);
        assert!(first.skipped_malformed >= 2);
        assert!(!original.exists());
        assert!(original
            .with_file_name(format!(
                "{}{MIGRATED_SUFFIX}",
                original.file_name().unwrap().to_str().unwrap()
            ))
            .exists());
        let imported = load_client_status(&store, "client-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(imported["report"]["addons"][0]["state"], "verified");
        let kept = load_client_status(&store, "client-kept")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kept["report"]["addons"][0]["state"], "verified_cached");
        assert!(status_dir.join("broken.json").exists());

        let second = store.import_legacy_client_addon_status().await.unwrap();
        assert_eq!(second.imported, 0);
        assert_eq!(second.skipped_existing, 0);
        let still = load_client_status(&store, "client-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(still["report"]["addons"][0]["state"], "verified");

        if let Some(value) = old_data_root {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }
        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn save_does_not_write_addon_client_status_files() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let root = std::env::temp_dir().join(format!(
            "screentra-client-status-no-files-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let data_root = root.join("data");
        fs::create_dir_all(&data_root).unwrap();
        let old_data_root = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_root);
        }
        let store = StateStore::new(crate::test_db::store().await);
        save_client_status(&store, "client-1", sample_report("verified"))
            .await
            .unwrap();
        assert!(!data_root.join(STATUS_DIR_NAME).exists());
        if let Some(value) = old_data_root {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }
        let _ = fs::remove_dir_all(root);
    }
}
