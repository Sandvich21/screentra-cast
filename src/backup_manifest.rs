//! Backup archive manifest (`data/backup-manifest.json`).
//!
//! New archives record the server version, applied schema migrations, media
//! layout, hash-migration state, and `media_objects` SHA-256 values. Restore
//! validates the manifest when it is present and stays compatible with older
//! archives that have none.

use crate::media_catalog::{self};
use crate::postgres::PostgresStore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

pub const MANIFEST_ARCHIVE_PATH: &str = "data/backup-manifest.json";
pub const MANIFEST_FILE_NAME: &str = "backup-manifest.json";
pub const CONSISTENCY_MODE_READ_ONLY: &str = "consistent_read_only";
pub const MEDIA_LAYOUT_DATA_DIR: &str = "data_dir";
pub const MEDIA_LAYOUT_LEGACY_CWD: &str = "legacy_cwd";

const HASH_BUF: usize = 64 * 1024;
const MAX_MANIFEST_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupManifest {
    pub server_version: String,
    pub schema_migrations: Vec<String>,
    pub media_layout: String,
    pub hash_migration_state: HashMigrationState,
    pub media_objects: Vec<ManifestMediaObject>,
    pub consistency_mode: String,
    pub consistent_read_only: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HashMigrationState {
    pub completed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    pub object_count: usize,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestMediaObject {
    pub category: String,
    pub stored_name: String,
    pub sha256: String,
    pub size_bytes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupSidecarMetadata {
    consistency_mode: String,
    consistent_read_only: bool,
}

pub fn sidecar_path(archive_path: &str) -> PathBuf {
    PathBuf::from(format!("{archive_path}.meta.json"))
}

pub fn write_backup_sidecar_metadata(
    archive_path: &str,
    consistency_mode: &str,
    consistent_read_only: bool,
) -> Result<(), String> {
    let payload = BackupSidecarMetadata {
        consistency_mode: consistency_mode.to_string(),
        consistent_read_only,
    };
    let bytes = serde_json::to_vec_pretty(&payload)
        .map_err(|error| format!("serialize backup metadata: {error}"))?;
    let path = sidecar_path(archive_path);
    fs::write(&path, bytes).map_err(|error| format!("write backup metadata: {error}"))?;
    restrict_sidecar(&path)?;
    Ok(())
}

pub fn read_backup_sidecar_metadata(archive_path: &str) -> (Option<String>, Option<bool>) {
    let path = sidecar_path(archive_path);
    let Ok(bytes) = fs::read(&path) else {
        return (None, None);
    };
    match serde_json::from_slice::<BackupSidecarMetadata>(&bytes) {
        Ok(parsed) => (
            Some(parsed.consistency_mode),
            Some(parsed.consistent_read_only),
        ),
        Err(_) => (None, None),
    }
}

fn restrict_sidecar(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(path)
            .map_err(|error| format!("inspect backup metadata: {error}"))?
            .permissions();
        permissions.set_mode(0o600);
        fs::set_permissions(path, permissions)
            .map_err(|error| format!("restrict backup metadata: {error}"))?;
    }
    Ok(())
}

pub fn detect_media_layout(install_dir: &Path, data_dir: &Path) -> Result<String, String> {
    if legacy_media_files_present(install_dir)? {
        Ok(MEDIA_LAYOUT_LEGACY_CWD.to_string())
    } else {
        let _ = data_dir;
        Ok(MEDIA_LAYOUT_DATA_DIR.to_string())
    }
}

pub fn legacy_media_files_present(install_dir: &Path) -> Result<bool, String> {
    Ok(
        tree_has_files(&install_dir.join("uploads"))?
            || tree_has_files(&install_dir.join("trash"))?,
    )
}

fn tree_has_files(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(format!(
            "{} is a symlink; media roots must be real directories",
            path.display()
        )),
        Ok(metadata) if metadata.is_dir() => dir_has_files(path),
        Ok(_) => Err(format!("{} exists and is not a directory", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("inspect {}: {error}", path.display())),
    }
}

fn dir_has_files(path: &Path) -> Result<bool, String> {
    let entries =
        fs::read_dir(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("read {}: {error}", path.display()))?;
        let child = entry.path();
        let metadata = fs::symlink_metadata(&child)
            .map_err(|error| format!("inspect {}: {error}", child.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "{} is a symlink; backups refuse symlink media entries",
                child.display()
            ));
        }
        if metadata.is_file() {
            return Ok(true);
        }
        if metadata.is_dir() && dir_has_files(&child)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub async fn build_manifest(
    store: &PostgresStore,
    install_dir: &Path,
    data_dir: &Path,
    created_at: &str,
) -> Result<BackupManifest, String> {
    let schema_migrations = store.list_schema_migrations().await?;
    let media_objects = store.list_media_objects().await.unwrap_or_default();
    let migrations = store.list_media_migrations().await.unwrap_or_default();
    let hash_row = migrations
        .iter()
        .find(|(step, _, _)| step == media_catalog::HASH_MIGRATION_STEP);
    let completed = hash_row.is_some();
    let unhashed = media_catalog::unhashed_media_present().await;
    let status = if completed && !unhashed {
        "completed"
    } else if completed {
        "completed_with_unhashed_files"
    } else if media_objects.is_empty() && !unhashed {
        "not_required"
    } else {
        "pending"
    };
    Ok(BackupManifest {
        server_version: crate::version::VERSION.to_string(),
        schema_migrations,
        media_layout: detect_media_layout(install_dir, data_dir)?,
        hash_migration_state: HashMigrationState {
            completed,
            step: hash_row.map(|(step, _, _)| step.clone()),
            completed_at: hash_row.map(|(_, completed_at, _)| completed_at.clone()),
            object_count: media_objects.len(),
            status: status.to_string(),
        },
        media_objects: media_objects
            .into_iter()
            .map(|object| ManifestMediaObject {
                category: object.category,
                stored_name: object.stored_name,
                sha256: object.sha256,
                size_bytes: object.size_bytes,
            })
            .collect(),
        consistency_mode: CONSISTENCY_MODE_READ_ONLY.to_string(),
        consistent_read_only: true,
        created_at: created_at.to_string(),
    })
}

pub fn write_manifest_file(path: &Path, manifest: &BackupManifest) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|error| format!("serialize backup manifest: {error}"))?;
    fs::write(path, bytes).map_err(|error| format!("write backup manifest: {error}"))?;
    Ok(())
}

pub fn read_manifest_file(path: &Path) -> Result<BackupManifest, String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|error| format!("inspect backup manifest: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err("backup manifest is not a regular file".to_string());
    }
    if metadata.len() > MAX_MANIFEST_BYTES {
        return Err("backup manifest exceeds its size limit".to_string());
    }
    let bytes = fs::read(path).map_err(|error| format!("read backup manifest: {error}"))?;
    serde_json::from_slice(&bytes)
        .map_err(|error| format!("backup manifest is not valid JSON: {error}"))
}

pub fn validate_manifest(manifest: &BackupManifest) -> Result<(), String> {
    if manifest.server_version.trim().is_empty() {
        return Err("backup manifest is missing server_version".to_string());
    }
    if manifest.created_at.trim().is_empty() {
        return Err("backup manifest is missing created_at".to_string());
    }
    if manifest.media_layout != MEDIA_LAYOUT_DATA_DIR
        && manifest.media_layout != MEDIA_LAYOUT_LEGACY_CWD
    {
        return Err(format!(
            "backup manifest has unknown media_layout {:?}",
            manifest.media_layout
        ));
    }
    if manifest.consistency_mode.trim().is_empty() {
        return Err("backup manifest is missing consistency_mode".to_string());
    }
    reject_unknown_schema_migrations(&manifest.schema_migrations)?;
    for object in &manifest.media_objects {
        validate_media_object_entry(object)?;
    }
    Ok(())
}

pub fn reject_unknown_schema_migrations(archive_migrations: &[String]) -> Result<(), String> {
    let known: HashSet<&str> = crate::postgres::known_schema_migration_ids()
        .into_iter()
        .collect();
    let unknown: Vec<&str> = archive_migrations
        .iter()
        .map(String::as_str)
        .filter(|version| !known.contains(version))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    Err(format!(
        "backup archive schema_migrations are newer than this server: unknown migration id(s) {}. Upgrade this binary before restoring.",
        unknown.join(", ")
    ))
}

fn validate_media_object_entry(object: &ManifestMediaObject) -> Result<(), String> {
    if object.category.is_empty()
        || object.category.contains('/')
        || object.category.contains('\\')
        || object.category.contains("..")
    {
        return Err(format!(
            "backup manifest has an unsafe media category {:?}",
            object.category
        ));
    }
    if object.stored_name.is_empty()
        || object.stored_name.contains('/')
        || object.stored_name.contains('\\')
        || object.stored_name.contains("..")
    {
        return Err(format!(
            "backup manifest has an unsafe stored_name {:?}",
            object.stored_name
        ));
    }
    if object.sha256.len() != 64 || !object.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!(
            "backup manifest has an invalid sha256 for {}/{}",
            object.category, object.stored_name
        ));
    }
    if object.size_bytes < 0 {
        return Err(format!(
            "backup manifest has a negative size for {}/{}",
            object.category, object.stored_name
        ));
    }
    Ok(())
}

/// Verify extracted media files against manifest SHA-256 entries.
///
/// `extract_root` is the staging directory that contains `app/` and `data/`.
pub fn verify_extracted_media(
    extract_root: &Path,
    manifest: &BackupManifest,
) -> Result<(), String> {
    if manifest.media_objects.is_empty() {
        return Ok(());
    }
    let media_root = if manifest.media_layout == MEDIA_LAYOUT_LEGACY_CWD {
        extract_root.join("app").join("uploads")
    } else {
        extract_root.join("data").join("uploads")
    };
    for object in &manifest.media_objects {
        let path = media_root.join(&object.category).join(&object.stored_name);
        let metadata = fs::symlink_metadata(&path).map_err(|_| {
            format!(
                "backup manifest media file is missing: {}/{}",
                object.category, object.stored_name
            )
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(format!(
                "backup manifest media path is not a regular file: {}/{}",
                object.category, object.stored_name
            ));
        }
        if metadata.len() as i64 != object.size_bytes {
            return Err(format!(
                "backup manifest size mismatch for {}/{}: archive has {} bytes, manifest lists {}",
                object.category,
                object.stored_name,
                metadata.len(),
                object.size_bytes
            ));
        }
        let digest = sha256_file(&path)?;
        if !digest.eq_ignore_ascii_case(&object.sha256) {
            return Err(format!(
                "backup manifest SHA-256 mismatch for {}/{}",
                object.category, object.stored_name
            ));
        }
    }
    Ok(())
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; HASH_BUF];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_encode(&hasher.finalize()))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Load and validate a manifest from an extracted archive root, if present.
pub fn load_extracted_manifest(extract_root: &Path) -> Result<Option<BackupManifest>, String> {
    let path = extract_root.join("data").join(MANIFEST_FILE_NAME);
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            let manifest = read_manifest_file(&path)?;
            validate_manifest(&manifest)?;
            verify_extracted_media(extract_root, &manifest)?;
            Ok(Some(manifest))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("inspect backup manifest: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_future_migration_ids_are_rejected() {
        let error = reject_unknown_schema_migrations(&[
            "0001_initial".to_string(),
            "9999_future_schema".to_string(),
        ])
        .expect_err("future migration must be rejected");
        assert!(error.contains("9999_future_schema"), "{error}");
        assert!(error.contains("newer than this server"), "{error}");
    }

    #[test]
    fn known_schema_migrations_are_accepted() {
        let known: Vec<String> = crate::postgres::known_schema_migration_ids()
            .into_iter()
            .map(str::to_string)
            .collect();
        reject_unknown_schema_migrations(&known).unwrap();
    }
}
