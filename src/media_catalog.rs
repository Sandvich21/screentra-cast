//! Content-hashed media catalog: objects, aliases, trash metadata, and URL rewrite.
//!
//! User-facing uploads (`images`, `videos`, `audio`, `templates`, `icons`,
//! `misc`) are stored as `<sha256>.<ext>`. Every object keeps at least one
//! alias so `/uploads/<category>/<alias>` and `GET /api/files/{category}` keep
//! working. Fonts, the Google Fonts preview cache, and print-job rasters keep
//! their existing filenames.

use crate::postgres::PostgresStore;
use crate::storage::{default_storage, LocalFsStorage, StorageError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

/// Categories whose files are content-hashed. Fonts and internal caches stay named.
pub const HASHED_MEDIA_CATEGORIES: &[&str] =
    &["images", "videos", "audio", "templates", "icons", "misc"];

pub const HASH_MIGRATION_STEP: &str = "hash-existing-media";
pub const HASH_MIGRATION_REVERSE_STEP: &str = "hash-existing-media-reverse";

const HASH_BUF: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaObject {
    pub category: String,
    pub stored_name: String,
    pub sha256: String,
    pub size_bytes: i64,
    pub content_type: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaAlias {
    pub category: String,
    pub alias_name: String,
    pub stored_name: String,
    pub display_name: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaTrash {
    pub trash_id: String,
    pub category: String,
    pub original_name: String,
    pub stored_name: String,
    pub deleted_at: String,
}

pub fn is_hashed_category(category: &str) -> bool {
    HASHED_MEDIA_CATEGORIES.contains(&category)
}

/// True when `name` is `<64 hex>.<ext>` (or a bare 64-hex digest).
pub fn is_hashed_stored_name(name: &str) -> bool {
    let stem = name.split_once('.').map(|(stem, _)| stem).unwrap_or(name);
    stem.len() == 64 && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn extension_of(name: &str) -> &str {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
}

pub fn hashed_stored_name(sha256: &str, ext: &str) -> String {
    if ext.is_empty() {
        sha256.to_string()
    } else {
        format!("{sha256}.{ext}")
    }
}

pub fn content_type_for_ext(ext: &str) -> Option<&'static str> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "txt" => "text/plain",
        _ => return None,
    })
}

pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn sha256_path(path: &Path) -> Result<(String, u64), String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|error| format!("stat {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() {
        return Err(format!("symlink rejected: {}", path.display()));
    }
    if !metadata.is_file() {
        return Err(format!("not a regular file: {}", path.display()));
    }
    let mut file = File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; HASH_BUF];
    let mut size = 0u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size = size.saturating_add(read as u64);
    }
    Ok((format!("{:x}", hasher.finalize()), size))
}

/// Copy `src` to `dest` without creating a symlink or hard link, then verify SHA-256.
pub fn copy_verified(src: &Path, dest: &Path, expected_hash: &str) -> Result<(), String> {
    let src_meta =
        fs::symlink_metadata(src).map_err(|error| format!("stat {}: {error}", src.display()))?;
    if src_meta.file_type().is_symlink() {
        return Err(format!("symlink rejected: {}", src.display()));
    }
    if dest.exists() {
        let dest_meta = fs::symlink_metadata(dest)
            .map_err(|error| format!("stat {}: {error}", dest.display()))?;
        if dest_meta.file_type().is_symlink() {
            return Err(format!("symlink rejected: {}", dest.display()));
        }
        let (existing, _) = sha256_path(dest)?;
        if existing == expected_hash {
            return Ok(());
        }
        return Err(format!(
            "refusing to overwrite {} (existing hash {existing}, expected {expected_hash})",
            dest.display()
        ));
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    let tmp = dest.with_file_name(format!(".hash-copy-{}", uuid::Uuid::new_v4()));
    {
        let mut input =
            File::open(src).map_err(|error| format!("open {}: {error}", src.display()))?;
        let mut output =
            File::create(&tmp).map_err(|error| format!("create {}: {error}", tmp.display()))?;
        let mut buffer = [0u8; HASH_BUF];
        loop {
            let read = input
                .read(&mut buffer)
                .map_err(|error| format!("read {}: {error}", src.display()))?;
            if read == 0 {
                break;
            }
            output
                .write_all(&buffer[..read])
                .map_err(|error| format!("write {}: {error}", tmp.display()))?;
        }
        output
            .sync_all()
            .map_err(|error| format!("fsync {}: {error}", tmp.display()))?;
    }
    let (copied_hash, _) = sha256_path(&tmp)?;
    if copied_hash != expected_hash {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "SHA-256 mismatch after copying {}: expected {expected_hash}, got {copied_hash}",
            dest.display()
        ));
    }
    fs::rename(&tmp, dest).map_err(|error| {
        let _ = fs::remove_file(&tmp);
        format!("place {}: {error}", dest.display())
    })?;
    Ok(())
}

pub fn object_path(
    storage: &LocalFsStorage,
    category: &str,
    name: &str,
) -> Result<std::path::PathBuf, String> {
    storage
        .contained_category_dir(category)
        .map(|dir| dir.join(name))
        .map_err(|error| error.to_string())
}

/// Map of `(category, alias_or_old_name)` -> hashed stored name.
pub type AliasMap = HashMap<(String, String), String>;

/// Rewrite `/uploads/<category>/<name>` occurrences using `map`.
///
/// A string that equals the URL (optionally followed by a query or fragment)
/// is replaced. Occurrences inside longer strings such as CSS `url(...)` are
/// replaced only when they form a complete path segment. Hashed names are
/// never keys in the alias map, so a second pass is a no-op.
pub fn rewrite_upload_urls_in_str(input: &str, map: &AliasMap) -> String {
    if map.is_empty() || !input.contains("/uploads/") {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if let Some(rel) = input[index..].find("/uploads/") {
            let start = index + rel;
            out.push_str(&input[index..start]);
            if let Some((consumed, replacement)) = match_upload_url(&input[start..], map) {
                out.push_str(&replacement);
                index = start + consumed;
                continue;
            }
            out.push_str("/uploads/");
            index = start + "/uploads/".len();
        } else {
            out.push_str(&input[index..]);
            break;
        }
    }
    out
}

fn match_upload_url(slice: &str, map: &AliasMap) -> Option<(usize, String)> {
    let rest = slice.strip_prefix("/uploads/")?;
    let slash = rest.find('/')?;
    let category = &rest[..slash];
    if category.is_empty() || !is_hashed_category(category) {
        return None;
    }
    let after_category = &rest[slash + 1..];
    let name_len = after_category
        .find(|ch: char| {
            matches!(
                ch,
                '"' | '\'' | ')' | '(' | ' ' | '\t' | '\n' | '\r' | '?' | '#' | '\\' | '<' | '>'
            )
        })
        .unwrap_or(after_category.len());
    if name_len == 0 {
        return None;
    }
    let name = &after_category[..name_len];
    if name.contains('/') || name.contains("..") {
        return None;
    }
    let stored = map.get(&(category.to_string(), name.to_string()))?;
    let prefix_len = "/uploads/".len() + category.len() + 1 + name.len();
    Some((prefix_len, format!("/uploads/{category}/{stored}")))
}

pub fn rewrite_json_value(value: &mut Value, map: &AliasMap) -> bool {
    match value {
        Value::String(text) => {
            let rewritten = rewrite_upload_urls_in_str(text, map);
            if rewritten != *text {
                *text = rewritten;
                true
            } else {
                false
            }
        }
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= rewrite_json_value(item, map);
            }
            changed
        }
        Value::Object(fields) => {
            let mut changed = false;
            for item in fields.values_mut() {
                changed |= rewrite_json_value(item, map);
            }
            changed
        }
        _ => false,
    }
}

pub fn rewrite_json_text(text: &str, map: &AliasMap) -> (String, bool) {
    match serde_json::from_str::<Value>(text) {
        Ok(mut value) => {
            let changed = rewrite_json_value(&mut value, map);
            if changed {
                (
                    serde_json::to_string(&value).unwrap_or_else(|_| text.to_string()),
                    true,
                )
            } else {
                (text.to_string(), false)
            }
        }
        Err(_) => {
            let rewritten = rewrite_upload_urls_in_str(text, map);
            let changed = rewritten != text;
            (rewritten, changed)
        }
    }
}

/// Collect `/uploads/<category>/<name>` references from a string.
pub fn collect_upload_refs(input: &str) -> Vec<(String, String)> {
    let mut refs = Vec::new();
    let mut seen = HashSet::new();
    let mut index = 0;
    while let Some(rel) = input[index..].find("/uploads/") {
        let start = index + rel;
        let slice = &input[start..];
        if let Some(rest) = slice.strip_prefix("/uploads/") {
            if let Some(slash) = rest.find('/') {
                let category = &rest[..slash];
                let after = &rest[slash + 1..];
                let name_len = after
                    .find(|ch: char| {
                        matches!(
                            ch,
                            '"' | '\''
                                | ')'
                                | '('
                                | ' '
                                | '\t'
                                | '\n'
                                | '\r'
                                | '?'
                                | '#'
                                | '\\'
                                | '<'
                                | '>'
                        )
                    })
                    .unwrap_or(after.len());
                if !category.is_empty() && name_len > 0 {
                    let name = &after[..name_len];
                    if !name.contains('/') && !name.contains("..") {
                        let key = (category.to_string(), name.to_string());
                        if seen.insert(key.clone()) {
                            refs.push(key);
                        }
                    }
                }
            }
        }
        index = start + "/uploads/".len();
    }
    refs
}

pub fn collect_upload_refs_from_json_text(text: &str) -> Vec<(String, String)> {
    match serde_json::from_str::<Value>(text) {
        Ok(value) => {
            let mut refs = Vec::new();
            collect_upload_refs_from_value(&value, &mut refs);
            refs
        }
        Err(_) => collect_upload_refs(text),
    }
}

fn collect_upload_refs_from_value(value: &Value, refs: &mut Vec<(String, String)>) {
    match value {
        Value::String(text) => refs.extend(collect_upload_refs(text)),
        Value::Array(items) => {
            for item in items {
                collect_upload_refs_from_value(item, refs);
            }
        }
        Value::Object(fields) => {
            for item in fields.values() {
                collect_upload_refs_from_value(item, refs);
            }
        }
        _ => {}
    }
}

impl PostgresStore {
    pub async fn media_object_by_sha256(
        &self,
        sha256: &str,
    ) -> Result<Option<MediaObject>, String> {
        let row = self
            .db()
            .await?
            .query_opt(
                "SELECT category, stored_name, sha256, size_bytes, content_type, created_at
                 FROM media_objects
                 WHERE sha256=$1
                 ORDER BY CASE category
                    WHEN 'images' THEN 0
                    WHEN 'videos' THEN 1
                    ELSE 2
                 END, category, stored_name
                 LIMIT 1",
                &[&sha256],
            )
            .await
            .map_err(|error| format!("read media object by hash: {error}"))?;
        Ok(row.map(|row| media_object_from_row(&row)))
    }

    pub async fn media_object(
        &self,
        category: &str,
        stored_name: &str,
    ) -> Result<Option<MediaObject>, String> {
        let row = self
            .db()
            .await?
            .query_opt(
                "SELECT category, stored_name, sha256, size_bytes, content_type, created_at
                 FROM media_objects WHERE category=$1 AND stored_name=$2",
                &[&category, &stored_name],
            )
            .await
            .map_err(|error| format!("read media object: {error}"))?;
        Ok(row.map(|row| media_object_from_row(&row)))
    }

    pub async fn list_media_objects(&self) -> Result<Vec<MediaObject>, String> {
        let rows = self
            .db()
            .await?
            .query(
                "SELECT category, stored_name, sha256, size_bytes, content_type, created_at
                 FROM media_objects ORDER BY category, stored_name",
                &[],
            )
            .await
            .map_err(|error| format!("list media objects: {error}"))?;
        Ok(rows.iter().map(media_object_from_row).collect())
    }

    pub async fn list_media_migrations(&self) -> Result<Vec<(String, String, String)>, String> {
        let rows = self
            .db()
            .await?
            .query(
                "SELECT step, completed_at, report_json FROM media_migrations ORDER BY step",
                &[],
            )
            .await
            .map_err(|error| format!("list media migrations: {error}"))?;
        rows.into_iter()
            .map(|row| {
                Ok((
                    row.try_get(0)
                        .map_err(|error| format!("read media migration step: {error}"))?,
                    row.try_get(1)
                        .map_err(|error| format!("read media migration completed_at: {error}"))?,
                    row.try_get(2)
                        .map_err(|error| format!("read media migration report: {error}"))?,
                ))
            })
            .collect()
    }

    pub async fn upsert_media_object(&self, object: &MediaObject) -> Result<(), String> {
        self.db()
            .await?
            .execute(
                "INSERT INTO media_objects
                    (category, stored_name, sha256, size_bytes, content_type, created_at)
                 VALUES ($1,$2,$3,$4,$5,$6)
                 ON CONFLICT (category, stored_name) DO UPDATE SET
                    sha256 = EXCLUDED.sha256,
                    size_bytes = EXCLUDED.size_bytes,
                    content_type = COALESCE(EXCLUDED.content_type, media_objects.content_type)",
                &[
                    &object.category,
                    &object.stored_name,
                    &object.sha256,
                    &object.size_bytes,
                    &object.content_type,
                    &object.created_at,
                ],
            )
            .await
            .map_err(|error| format!("upsert media object: {error}"))?;
        Ok(())
    }

    pub async fn media_alias(
        &self,
        category: &str,
        alias_name: &str,
    ) -> Result<Option<MediaAlias>, String> {
        let row = self
            .db()
            .await?
            .query_opt(
                "SELECT category, alias_name, stored_name, display_name, created_at
                 FROM media_aliases WHERE category=$1 AND alias_name=$2",
                &[&category, &alias_name],
            )
            .await
            .map_err(|error| format!("read media alias: {error}"))?;
        Ok(row.map(|row| media_alias_from_row(&row)))
    }

    pub async fn list_media_aliases(&self, category: &str) -> Result<Vec<MediaAlias>, String> {
        let rows = self
            .db()
            .await?
            .query(
                "SELECT category, alias_name, stored_name, display_name, created_at
                 FROM media_aliases WHERE category=$1 ORDER BY alias_name",
                &[&category],
            )
            .await
            .map_err(|error| format!("list media aliases: {error}"))?;
        Ok(rows.iter().map(media_alias_from_row).collect())
    }

    pub async fn list_all_media_aliases(&self) -> Result<Vec<MediaAlias>, String> {
        let rows = self
            .db()
            .await?
            .query(
                "SELECT category, alias_name, stored_name, display_name, created_at
                 FROM media_aliases ORDER BY category, alias_name",
                &[],
            )
            .await
            .map_err(|error| format!("list all media aliases: {error}"))?;
        Ok(rows.iter().map(media_alias_from_row).collect())
    }

    pub async fn upsert_media_alias(&self, alias: &MediaAlias) -> Result<(), String> {
        self.db()
            .await?
            .execute(
                "INSERT INTO media_aliases
                    (category, alias_name, stored_name, display_name, created_at)
                 VALUES ($1,$2,$3,$4,$5)
                 ON CONFLICT (category, alias_name) DO UPDATE SET
                    stored_name = EXCLUDED.stored_name,
                    display_name = COALESCE(EXCLUDED.display_name, media_aliases.display_name)",
                &[
                    &alias.category,
                    &alias.alias_name,
                    &alias.stored_name,
                    &alias.display_name,
                    &alias.created_at,
                ],
            )
            .await
            .map_err(|error| format!("upsert media alias: {error}"))?;
        Ok(())
    }

    pub async fn delete_media_alias(
        &self,
        category: &str,
        alias_name: &str,
    ) -> Result<Option<MediaAlias>, String> {
        let existing = self.media_alias(category, alias_name).await?;
        if existing.is_some() {
            self.db()
                .await?
                .execute(
                    "DELETE FROM media_aliases WHERE category=$1 AND alias_name=$2",
                    &[&category, &alias_name],
                )
                .await
                .map_err(|error| format!("delete media alias: {error}"))?;
        }
        Ok(existing)
    }

    pub async fn alias_ref_count(&self, category: &str, stored_name: &str) -> Result<i64, String> {
        let row = self
            .db()
            .await?
            .query_one(
                "SELECT COUNT(*) FROM media_aliases WHERE category=$1 AND stored_name=$2",
                &[&category, &stored_name],
            )
            .await
            .map_err(|error| format!("count alias refs: {error}"))?;
        Ok(row.get(0))
    }

    pub async fn trash_ref_count(&self, category: &str, stored_name: &str) -> Result<i64, String> {
        let row = self
            .db()
            .await?
            .query_one(
                "SELECT COUNT(*) FROM media_trash WHERE category=$1 AND stored_name=$2",
                &[&category, &stored_name],
            )
            .await
            .map_err(|error| format!("count trash refs: {error}"))?;
        Ok(row.get(0))
    }

    pub async fn insert_media_trash(&self, trash: &MediaTrash) -> Result<(), String> {
        self.db()
            .await?
            .execute(
                "INSERT INTO media_trash
                    (trash_id, category, original_name, stored_name, deleted_at)
                 VALUES ($1,$2,$3,$4,$5)
                 ON CONFLICT (trash_id) DO UPDATE SET
                    category = EXCLUDED.category,
                    original_name = EXCLUDED.original_name,
                    stored_name = EXCLUDED.stored_name,
                    deleted_at = EXCLUDED.deleted_at",
                &[
                    &trash.trash_id,
                    &trash.category,
                    &trash.original_name,
                    &trash.stored_name,
                    &trash.deleted_at,
                ],
            )
            .await
            .map_err(|error| format!("insert media trash: {error}"))?;
        Ok(())
    }

    pub async fn media_trash(&self, trash_id: &str) -> Result<Option<MediaTrash>, String> {
        let row = self
            .db()
            .await?
            .query_opt(
                "SELECT trash_id, category, original_name, stored_name, deleted_at
                 FROM media_trash WHERE trash_id=$1",
                &[&trash_id],
            )
            .await
            .map_err(|error| format!("read media trash: {error}"))?;
        Ok(row.map(|row| media_trash_from_row(&row)))
    }

    pub async fn list_media_trash(&self) -> Result<Vec<MediaTrash>, String> {
        let rows = self
            .db()
            .await?
            .query(
                "SELECT trash_id, category, original_name, stored_name, deleted_at
                 FROM media_trash ORDER BY deleted_at DESC",
                &[],
            )
            .await
            .map_err(|error| format!("list media trash: {error}"))?;
        Ok(rows.iter().map(media_trash_from_row).collect())
    }

    pub async fn delete_media_trash(&self, trash_id: &str) -> Result<Option<MediaTrash>, String> {
        let existing = self.media_trash(trash_id).await?;
        if existing.is_some() {
            self.db()
                .await?
                .execute("DELETE FROM media_trash WHERE trash_id=$1", &[&trash_id])
                .await
                .map_err(|error| format!("delete media trash: {error}"))?;
        }
        Ok(existing)
    }

    pub async fn record_media_migration(
        &self,
        step: &str,
        report_json: &str,
    ) -> Result<(), String> {
        let completed_at = now_rfc3339();
        self.db()
            .await?
            .execute(
                "INSERT INTO media_migrations (step, completed_at, report_json)
                 VALUES ($1,$2,$3)
                 ON CONFLICT (step) DO UPDATE SET
                    completed_at = EXCLUDED.completed_at,
                    report_json = EXCLUDED.report_json",
                &[&step, &completed_at, &report_json],
            )
            .await
            .map_err(|error| format!("record media migration: {error}"))?;
        Ok(())
    }

    pub async fn media_migration_report(&self, step: &str) -> Result<Option<String>, String> {
        let row = self
            .db()
            .await?
            .query_opt(
                "SELECT report_json FROM media_migrations WHERE step=$1",
                &[&step],
            )
            .await
            .map_err(|error| format!("read media migration: {error}"))?;
        Ok(row.map(|row| row.get(0)))
    }

    pub async fn delete_media_migration(&self, step: &str) -> Result<(), String> {
        self.db()
            .await?
            .execute("DELETE FROM media_migrations WHERE step=$1", &[&step])
            .await
            .map_err(|error| format!("delete media migration: {error}"))?;
        Ok(())
    }

    pub async fn alias_rewrite_map(&self) -> Result<AliasMap, String> {
        let aliases = self.list_all_media_aliases().await?;
        let mut map = AliasMap::new();
        for alias in aliases {
            if alias.alias_name == alias.stored_name {
                continue;
            }
            if is_hashed_stored_name(&alias.alias_name) {
                continue;
            }
            map.insert((alias.category, alias.alias_name), alias.stored_name);
        }
        Ok(map)
    }

    pub async fn reverse_alias_rewrite_map(&self) -> Result<AliasMap, String> {
        let aliases = self.list_all_media_aliases().await?;
        let mut chosen: HashMap<(String, String), MediaAlias> = HashMap::new();
        for alias in aliases {
            if alias.alias_name == alias.stored_name {
                continue;
            }
            let key = (alias.category.clone(), alias.stored_name.clone());
            match chosen.get(&key) {
                Some(existing) if existing.created_at <= alias.created_at => {}
                _ => {
                    chosen.insert(key, alias);
                }
            }
        }
        let mut map = AliasMap::new();
        for ((category, stored_name), alias) in chosen {
            map.insert((category, stored_name), alias.alias_name);
        }
        Ok(map)
    }
}

fn media_object_from_row(row: &tokio_postgres::Row) -> MediaObject {
    MediaObject {
        category: row.get(0),
        stored_name: row.get(1),
        sha256: row.get(2),
        size_bytes: row.get(3),
        content_type: row.get(4),
        created_at: row.get(5),
    }
}

fn media_alias_from_row(row: &tokio_postgres::Row) -> MediaAlias {
    MediaAlias {
        category: row.get(0),
        alias_name: row.get(1),
        stored_name: row.get(2),
        display_name: row.get(3),
        created_at: row.get(4),
    }
}

fn media_trash_from_row(row: &tokio_postgres::Row) -> MediaTrash {
    MediaTrash {
        trash_id: row.get(0),
        category: row.get(1),
        original_name: row.get(2),
        stored_name: row.get(3),
        deleted_at: row.get(4),
    }
}

/// Store `bytes` (or an already-written temp file) as a hashed object and alias.
pub async fn store_hashed_bytes(
    store: &PostgresStore,
    category: &str,
    alias_name: &str,
    display_name: Option<&str>,
    ext: &str,
    bytes: &[u8],
) -> Result<(String, u64), String> {
    let storage = default_storage();
    storage
        .ensure_category(category)
        .map_err(|error| error.to_string())?;
    let sha256 = sha256_bytes(bytes);
    let stored_name = hashed_stored_name(&sha256, ext);
    if !storage.exists(category, &stored_name) {
        storage
            .put(category, &stored_name, bytes)
            .map_err(|error| error.to_string())?;
    }
    register_hashed_object(
        store,
        category,
        &stored_name,
        &sha256,
        bytes.len() as u64,
        ext,
        alias_name,
        display_name,
    )
    .await?;
    Ok((stored_name, bytes.len() as u64))
}

/// Hash a finished temp file, move or dedupe it onto `<sha256>.<ext>`, and record the alias.
pub async fn store_hashed_temp_file(
    store: &PostgresStore,
    category: &str,
    temp_name: &str,
    alias_name: &str,
    display_name: Option<&str>,
    ext: &str,
) -> Result<(String, u64), String> {
    let storage = default_storage();
    let temp_path = object_path(&storage, category, temp_name)?;
    let (sha256, size) = sha256_path(&temp_path)?;
    let stored_name = hashed_stored_name(&sha256, ext);
    if storage.exists(category, &stored_name) {
        let _ = storage.delete(category, temp_name);
    } else {
        storage
            .rename_within_category(category, temp_name, &stored_name)
            .map_err(|error| error.to_string())?;
    }
    register_hashed_object(
        store,
        category,
        &stored_name,
        &sha256,
        size,
        ext,
        alias_name,
        display_name,
    )
    .await?;
    Ok((stored_name, size))
}

async fn register_hashed_object(
    store: &PostgresStore,
    category: &str,
    stored_name: &str,
    sha256: &str,
    size: u64,
    ext: &str,
    alias_name: &str,
    display_name: Option<&str>,
) -> Result<(), String> {
    let previous = store.media_alias(category, alias_name).await?;
    store
        .upsert_media_object(&MediaObject {
            category: category.to_string(),
            stored_name: stored_name.to_string(),
            sha256: sha256.to_string(),
            size_bytes: size as i64,
            content_type: content_type_for_ext(ext).map(str::to_string),
            created_at: now_rfc3339(),
        })
        .await?;
    store
        .upsert_media_alias(&MediaAlias {
            category: category.to_string(),
            alias_name: alias_name.to_string(),
            stored_name: stored_name.to_string(),
            display_name: display_name.map(str::to_string),
            created_at: previous
                .as_ref()
                .map(|alias| alias.created_at.clone())
                .unwrap_or_else(now_rfc3339),
        })
        .await?;
    if let Some(previous) = previous {
        if previous.stored_name != stored_name {
            maybe_delete_unreferenced_object(store, category, &previous.stored_name).await?;
        }
    }
    Ok(())
}

pub async fn maybe_delete_unreferenced_object(
    store: &PostgresStore,
    category: &str,
    stored_name: &str,
) -> Result<bool, String> {
    let aliases = store.alias_ref_count(category, stored_name).await?;
    let trash = store.trash_ref_count(category, stored_name).await?;
    if aliases > 0 || trash > 0 {
        return Ok(false);
    }
    let storage = default_storage();
    if storage.exists(category, stored_name) {
        storage
            .delete(category, stored_name)
            .map_err(|error| error.to_string())?;
    }
    store
        .db()
        .await?
        .execute(
            "DELETE FROM media_objects WHERE category=$1 AND stored_name=$2",
            &[&category, &stored_name],
        )
        .await
        .map_err(|error| format!("delete media object: {error}"))?;
    Ok(true)
}

/// Resolve `/uploads/<category>/<name>` to the on-disk stored name.
///
/// Order: stored object or unmigrated file named `<name>`, then alias lookup.
pub async fn resolve_upload_name(
    store: &PostgresStore,
    category: &str,
    name: &str,
) -> Result<Option<ResolvedUpload>, String> {
    let storage = default_storage();
    if storage.exists(category, name) {
        return Ok(Some(ResolvedUpload {
            stored_name: name.to_string(),
            hashed_url: is_hashed_stored_name(name),
        }));
    }
    if !is_hashed_category(category) {
        return Ok(None);
    }
    if let Some(alias) = store.media_alias(category, name).await? {
        if storage.exists(category, &alias.stored_name) {
            return Ok(Some(ResolvedUpload {
                stored_name: alias.stored_name,
                hashed_url: false,
            }));
        }
    }
    Ok(None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedUpload {
    pub stored_name: String,
    /// True when the request already used the hashed object name.
    pub hashed_url: bool,
}

pub async fn trash_alias_or_legacy_file(
    store: &PostgresStore,
    category: &str,
    name: &str,
    trash_id: &str,
) -> Result<(), String> {
    let storage = default_storage();
    if let Some(alias) = store.media_alias(category, name).await? {
        store.delete_media_alias(category, name).await?;
        store
            .insert_media_trash(&MediaTrash {
                trash_id: trash_id.to_string(),
                category: category.to_string(),
                original_name: name.to_string(),
                stored_name: alias.stored_name.clone(),
                deleted_at: now_rfc3339(),
            })
            .await?;
        maybe_delete_unreferenced_object(store, category, &alias.stored_name).await?;
        return Ok(());
    }
    if storage.exists(category, name) {
        storage
            .move_to_trash(category, name, trash_id)
            .map_err(storage_error_text)?;
        return Ok(());
    }
    Err("not found".to_string())
}

pub async fn restore_catalog_trash(
    store: &PostgresStore,
    trash_id: &str,
) -> Result<Option<(String, String)>, String> {
    let Some(trash) = store.media_trash(trash_id).await? else {
        return Ok(None);
    };
    let storage = default_storage();
    if !storage.exists(&trash.category, &trash.stored_name) {
        if storage.trash_entry_exists(trash_id) {
            storage
                .restore_from_trash(trash_id, &trash.category, &trash.stored_name)
                .map_err(storage_error_text)?;
        } else {
            return Err("stored object for trash entry is missing".to_string());
        }
    }
    store
        .upsert_media_alias(&MediaAlias {
            category: trash.category.clone(),
            alias_name: trash.original_name.clone(),
            stored_name: trash.stored_name.clone(),
            display_name: Some(trash.original_name.clone()),
            created_at: now_rfc3339(),
        })
        .await?;
    store.delete_media_trash(trash_id).await?;
    if storage.trash_entry_exists(trash_id) {
        let _ = fs::remove_file(storage.trash_root().join(trash_id));
    }
    Ok(Some((trash.category, trash.original_name)))
}

pub async fn purge_catalog_trash_older_than(
    store: &PostgresStore,
    cutoff_rfc3339: &str,
) -> Result<usize, String> {
    let entries = store.list_media_trash().await?;
    let mut removed = 0usize;
    for entry in entries {
        if entry.deleted_at.as_str() >= cutoff_rfc3339 {
            continue;
        }
        store.delete_media_trash(&entry.trash_id).await?;
        maybe_delete_unreferenced_object(store, &entry.category, &entry.stored_name).await?;
        let storage = default_storage();
        if storage.trash_entry_exists(&entry.trash_id) {
            let _ = fs::remove_file(storage.trash_root().join(&entry.trash_id));
        }
        removed += 1;
    }
    Ok(removed)
}

fn storage_error_text(error: StorageError) -> String {
    error.to_string()
}

pub async fn hash_migration_completed(store: &PostgresStore) -> Result<bool, String> {
    Ok(store
        .media_migration_report(HASH_MIGRATION_STEP)
        .await?
        .is_some())
}

pub async fn unhashed_media_present() -> bool {
    let storage = default_storage();
    for category in HASHED_MEDIA_CATEGORIES {
        if let Ok(entries) = storage.scan_category(category) {
            for entry in entries {
                if entry.is_file
                    && !entry.name.starts_with('.')
                    && !is_hashed_stored_name(&entry.name)
                {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashed_stored_name_detects_sha256_filenames() {
        let hash = "a".repeat(64);
        assert!(is_hashed_stored_name(&format!("{hash}.png")));
        assert!(is_hashed_stored_name(&hash));
        assert!(!is_hashed_stored_name("1700000000-uuid.png"));
        assert!(!is_hashed_stored_name("clip.mp4"));
    }

    #[test]
    fn rewrite_replaces_complete_upload_urls_and_is_idempotent() {
        let mut map = AliasMap::new();
        let hash = "b".repeat(64);
        map.insert(
            ("images".to_string(), "old.png".to_string()),
            format!("{hash}.png"),
        );
        let input = r#"{"url":"/uploads/images/old.png","css":"background:url(/uploads/images/old.png?x=1)","keep":"/uploads/images/other.png"}"#;
        let (once, changed) = rewrite_json_text(input, &map);
        assert!(changed);
        assert!(once.contains(&format!("/uploads/images/{hash}.png")));
        assert!(once.contains(&format!("/uploads/images/{hash}.png?x=1")));
        assert!(once.contains("/uploads/images/other.png"));
        let (twice, changed_again) = rewrite_json_text(&once, &map);
        assert!(!changed_again);
        assert_eq!(once, twice);
    }

    #[test]
    fn rewrite_leaves_fonts_and_print_jobs_alone() {
        let mut map = AliasMap::new();
        map.insert(
            ("images".to_string(), "old.png".to_string()),
            format!("{}.png", "c".repeat(64)),
        );
        let input = "/uploads/fonts/roboto-400.woff2 /uploads/print-jobs/job.png /uploads/google-fonts-cache/x.woff2";
        assert_eq!(rewrite_upload_urls_in_str(input, &map), input);
    }

    #[test]
    fn copy_verified_rejects_symlinks_and_checks_hash() {
        let root =
            std::env::temp_dir().join(format!("screentra-hash-copy-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let src = root.join("src.bin");
        fs::write(&src, b"payload").unwrap();
        let dest = root.join("dest.bin");
        let hash = sha256_bytes(b"payload");
        copy_verified(&src, &dest, &hash).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"payload");
        copy_verified(&src, &dest, &hash).unwrap();
        let link = root.join("link.bin");
        std::os::unix::fs::symlink(&src, &link).unwrap();
        assert!(copy_verified(&link, &root.join("nope.bin"), &hash)
            .unwrap_err()
            .contains("symlink"));
        let _ = fs::remove_dir_all(root);
    }

    struct CatalogFixture {
        root: std::path::PathBuf,
        data: std::path::PathBuf,
        store: std::sync::Arc<crate::postgres::PostgresStore>,
        old_data_dir: Option<std::ffi::OsString>,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl CatalogFixture {
        async fn new() -> Self {
            let guard = crate::PROCESS_ENV_TEST_LOCK
                .get_or_init(|| std::sync::Mutex::new(()))
                .lock()
                .unwrap();
            let root = std::env::temp_dir()
                .join(format!("screentra-media-catalog-{}", uuid::Uuid::new_v4()));
            let data = root.join("data");
            fs::create_dir_all(data.join("uploads/images")).unwrap();
            fs::create_dir_all(data.join("trash")).unwrap();
            let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", &data);
            }
            let store = crate::test_db::store().await;
            Self {
                root,
                data,
                store,
                old_data_dir,
                _guard: guard,
            }
        }
    }

    impl Drop for CatalogFixture {
        fn drop(&mut self) {
            if let Some(value) = &self.old_data_dir {
                unsafe {
                    std::env::set_var("SIGNAGE_DATA_DIR", value);
                }
            } else {
                unsafe {
                    std::env::remove_var("SIGNAGE_DATA_DIR");
                }
            }
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[tokio::test]
    async fn identical_uploads_dedupe_and_keep_separate_aliases() {
        let fixture = CatalogFixture::new().await;
        store_hashed_bytes(
            &fixture.store,
            "images",
            "one.png",
            Some("photo.png"),
            "png",
            b"same-image",
        )
        .await
        .unwrap();
        store_hashed_bytes(
            &fixture.store,
            "images",
            "two.png",
            Some("photo.png"),
            "png",
            b"same-image",
        )
        .await
        .unwrap();
        let hash = sha256_bytes(b"same-image");
        let stored = format!("{hash}.png");
        let files: Vec<_> = fs::read_dir(fixture.data.join("uploads/images"))
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files, vec![stored.clone()]);
        let first = fixture
            .store
            .media_alias("images", "one.png")
            .await
            .unwrap()
            .unwrap();
        let second = fixture
            .store
            .media_alias("images", "two.png")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.stored_name, stored);
        assert_eq!(second.stored_name, stored);
        let resolved = resolve_upload_name(&fixture.store, "images", "one.png")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resolved.stored_name, stored);
        assert!(!resolved.hashed_url);
        let hashed = resolve_upload_name(&fixture.store, "images", &stored)
            .await
            .unwrap()
            .unwrap();
        assert!(hashed.hashed_url);
    }

    #[tokio::test]
    async fn trash_keeps_object_until_last_alias_and_trash_ref_are_gone() {
        let fixture = CatalogFixture::new().await;
        store_hashed_bytes(
            &fixture.store,
            "images",
            "keep.png",
            Some("keep.png"),
            "png",
            b"shared",
        )
        .await
        .unwrap();
        store_hashed_bytes(
            &fixture.store,
            "images",
            "drop.png",
            Some("drop.png"),
            "png",
            b"shared",
        )
        .await
        .unwrap();
        let stored = format!("{}.png", sha256_bytes(b"shared"));
        trash_alias_or_legacy_file(
            &fixture.store,
            "images",
            "drop.png",
            "20260101_000000_000000_drop.png",
        )
        .await
        .unwrap();
        assert!(fixture
            .store
            .media_alias("images", "drop.png")
            .await
            .unwrap()
            .is_none());
        assert!(default_storage().exists("images", &stored));
        let trash = fixture
            .store
            .media_trash("20260101_000000_000000_drop.png")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(trash.category, "images");
        assert_eq!(trash.original_name, "drop.png");

        trash_alias_or_legacy_file(
            &fixture.store,
            "images",
            "keep.png",
            "20260101_000000_000001_keep.png",
        )
        .await
        .unwrap();
        assert!(
            default_storage().exists("images", &stored),
            "trash still references the object"
        );

        let restored = restore_catalog_trash(&fixture.store, "20260101_000000_000000_drop.png")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored, ("images".to_string(), "drop.png".to_string()));
        assert!(fixture
            .store
            .media_alias("images", "drop.png")
            .await
            .unwrap()
            .is_some());

        fixture
            .store
            .delete_media_trash("20260101_000000_000001_keep.png")
            .await
            .unwrap();
        maybe_delete_unreferenced_object(&fixture.store, "images", &stored)
            .await
            .unwrap();
        assert!(default_storage().exists("images", &stored));

        trash_alias_or_legacy_file(
            &fixture.store,
            "images",
            "drop.png",
            "20260101_000000_000002_drop.png",
        )
        .await
        .unwrap();
        fixture
            .store
            .delete_media_trash("20260101_000000_000002_drop.png")
            .await
            .unwrap();
        maybe_delete_unreferenced_object(&fixture.store, "images", &stored)
            .await
            .unwrap();
        assert!(!default_storage().exists("images", &stored));
    }
}
