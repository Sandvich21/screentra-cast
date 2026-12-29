//! Content-hash existing media files and rewrite database references.
//!
//! Run with the service stopped (read-only maintenance mode is a later PR):
//! `screentra-cast --migrate-media-hashes [--dry-run] [--reverse]`.
//! Copies are SHA-256 verified. Symlinks and hard links are never created.

use crate::media_catalog::{
    collect_upload_refs, collect_upload_refs_from_json_text, copy_verified, extension_of,
    hashed_stored_name, is_hashed_category, is_hashed_stored_name, now_rfc3339, object_path,
    rewrite_json_text, rewrite_upload_urls_in_str, sha256_path, AliasMap, MediaAlias, MediaObject,
    MediaTrash, HASHED_MEDIA_CATEGORIES, HASH_MIGRATION_REVERSE_STEP, HASH_MIGRATION_STEP,
};
use crate::postgres::PostgresStore;
use crate::storage::{default_storage, LocalFsStorage};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::fs;

const JSON_COLUMNS: &[JsonColumn] = &[
    JsonColumn::required("widgets", "id::text", "id::text = $2", "props"),
    JsonColumn::required(
        "layout_revisions",
        "layout_id || ':' || revision::text",
        "layout_id || ':' || revision::text = $2",
        "snapshot",
    ),
    JsonColumn::required("templates", "id::text", "id::text = $2", "layout_json"),
    JsonColumn::required("widget_presets", "id::text", "id::text = $2", "props_json"),
    JsonColumn::defensive(
        "addon_storage",
        "addon_id || ':' || storage_key",
        "addon_id || ':' || storage_key = $2",
        "value_json",
    ),
    JsonColumn::defensive(
        "layout_deliveries",
        "id::text",
        "id::text = $2",
        "payload_json",
    ),
    JsonColumn::defensive(
        "interactive_submissions",
        "id::text",
        "id::text = $2",
        "payload_json",
    ),
    JsonColumn::defensive("data_records", "id::text", "id::text = $2", "values_json"),
    JsonColumn::defensive(
        "esign_templates",
        "id::text",
        "id::text = $2",
        "definition_json",
    ),
    JsonColumn::defensive(
        "esign_template_versions",
        "template_id || ':' || version::text",
        "template_id || ':' || version::text = $2",
        "definition_json",
    ),
    JsonColumn::defensive(
        "esign_revisions",
        "document_id || ':' || revision::text",
        "document_id || ':' || revision::text = $2",
        "content_json",
    ),
    JsonColumn::defensive("esign_drafts", "id::text", "id::text = $2", "content_json"),
    JsonColumn::defensive(
        "esign_layout_entries",
        "id::text",
        "id::text = $2",
        "values_json",
    ),
    JsonColumn::defensive(
        "esign_template_drafts",
        "template_id::text",
        "template_id::text = $2",
        "definition_json",
    ),
    JsonColumn::defensive(
        "esign_settings",
        "key::text",
        "key::text = $2",
        "value_json",
    ),
    JsonColumn::defensive(
        "esign_workflow",
        "document_id::text",
        "document_id::text = $2",
        "state_json",
    ),
    JsonColumn::defensive(
        "esign_pending_entries",
        "id::text",
        "id::text = $2",
        "payload_json",
    ),
    JsonColumn::defensive("esign_audit", "id::text", "id::text = $2", "detail_json"),
    JsonColumn::defensive(
        "destination_settings",
        "key::text",
        "key::text = $2",
        "value_json",
    ),
];

#[derive(Clone, Copy)]
struct JsonColumn {
    table: &'static str,
    key_expr: &'static str,
    key_predicate: &'static str,
    column: &'static str,
    defensive: bool,
}

impl JsonColumn {
    const fn required(
        table: &'static str,
        key_expr: &'static str,
        key_predicate: &'static str,
        column: &'static str,
    ) -> Self {
        Self {
            table,
            key_expr,
            key_predicate,
            column,
            defensive: false,
        }
    }

    const fn defensive(
        table: &'static str,
        key_expr: &'static str,
        key_predicate: &'static str,
        column: &'static str,
    ) -> Self {
        Self {
            table,
            key_expr,
            key_predicate,
            column,
            defensive: true,
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct HashMigrateReport {
    pub dry_run: bool,
    pub reverse: bool,
    pub hashed_files: Vec<String>,
    pub aliases: Vec<String>,
    pub deduped: Vec<String>,
    pub trash_recorded: Vec<String>,
    pub rewritten_rows: Vec<String>,
    pub dangling: Vec<String>,
    pub removed_old_names: Vec<String>,
    pub restored_names: Vec<String>,
    pub notes: Vec<String>,
    pub rows_updated: u64,
}

impl HashMigrateReport {
    pub fn has_dangling(&self) -> bool {
        !self.dangling.is_empty()
    }
}

impl fmt::Display for HashMigrateReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mode = match (self.reverse, self.dry_run) {
            (true, true) => "reverse dry-run",
            (true, false) => "reverse",
            (false, true) => "forward dry-run",
            (false, false) => "forward",
        };
        writeln!(f, "media-hash migration ({mode})")?;
        for note in &self.notes {
            writeln!(f, "note: {note}")?;
        }
        for path in &self.hashed_files {
            writeln!(f, "hashed: {path}")?;
        }
        for path in &self.aliases {
            writeln!(f, "alias: {path}")?;
        }
        for path in &self.deduped {
            writeln!(f, "deduped: {path}")?;
        }
        for path in &self.trash_recorded {
            writeln!(f, "trash: {path}")?;
        }
        for row in &self.rewritten_rows {
            writeln!(f, "rewrote: {row}")?;
        }
        writeln!(f, "rows updated: {}", self.rows_updated)?;
        for item in &self.dangling {
            writeln!(f, "dangling: {item}")?;
        }
        for path in &self.removed_old_names {
            writeln!(f, "removed old name: {path}")?;
        }
        for path in &self.restored_names {
            writeln!(f, "restored: {path}")?;
        }
        Ok(())
    }
}

pub async fn run_cli(dry_run: bool, reverse: bool) -> Result<HashMigrateReport, String> {
    crate::postgres::apply_initial_schema().await?;
    let store = PostgresStore::connect().await?;
    migrate(&store, &default_storage(), dry_run, reverse).await
}

pub async fn migrate(
    store: &PostgresStore,
    storage: &LocalFsStorage,
    dry_run: bool,
    reverse: bool,
) -> Result<HashMigrateReport, String> {
    if reverse {
        migrate_reverse(store, storage, dry_run).await
    } else {
        migrate_forward(store, storage, dry_run).await
    }
}

async fn migrate_forward(
    store: &PostgresStore,
    storage: &LocalFsStorage,
    dry_run: bool,
) -> Result<HashMigrateReport, String> {
    let mut report = HashMigrateReport {
        dry_run,
        reverse: false,
        ..HashMigrateReport::default()
    };
    report.notes.push(
        "run with the service stopped; read-only maintenance mode is not part of this release"
            .to_string(),
    );

    let planned = plan_forward(storage)?;
    report.hashed_files = planned.hashed_files.clone();
    report.aliases = planned.aliases.clone();
    report.deduped = planned.deduped.clone();
    report.trash_recorded = planned.trash_recorded.clone();

    if dry_run {
        let map = planned.alias_map();
        let preview = preview_rewrite(store, &map, false).await?;
        report.rewritten_rows = preview.0;
        report.rows_updated = preview.1;
        report
            .notes
            .push("dry-run: no files or database rows were changed".to_string());
        return Ok(report);
    }

    apply_file_plan(store, storage, &planned).await?;
    record_fonts_and_internal(store, storage, &mut report).await?;

    let map = store.alias_rewrite_map().await?;
    let rewrite = rewrite_database(store, &map, false).await?;
    report.rewritten_rows = rewrite.0;
    report.rows_updated = rewrite.1;

    let dangling = verify_references(store, storage).await?;
    report.dangling = dangling;
    let report_json = serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_string());
    store
        .record_media_migration(HASH_MIGRATION_STEP, &report_json)
        .await?;

    if report.has_dangling() {
        return Err(format!(
            "media hash migration found dangling /uploads/ references; old filenames were left in place:\n{report}"
        ));
    }

    report.removed_old_names = remove_old_unhashed_names(storage, store).await?;
    crate::pg_notify::invalidate_all().await;
    let report_json = serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_string());
    store
        .record_media_migration(HASH_MIGRATION_STEP, &report_json)
        .await?;
    store
        .delete_media_migration(HASH_MIGRATION_REVERSE_STEP)
        .await?;
    Ok(report)
}

async fn migrate_reverse(
    store: &PostgresStore,
    storage: &LocalFsStorage,
    dry_run: bool,
) -> Result<HashMigrateReport, String> {
    let mut report = HashMigrateReport {
        dry_run,
        reverse: true,
        ..HashMigrateReport::default()
    };
    let aliases = store.list_all_media_aliases().await?;
    for alias in &aliases {
        if alias.alias_name == alias.stored_name {
            continue;
        }
        if !is_hashed_category(&alias.category) {
            continue;
        }
        report
            .restored_names
            .push(format!("{}/{}", alias.category, alias.alias_name));
    }
    if dry_run {
        let map = store.reverse_alias_rewrite_map().await?;
        let preview = preview_rewrite(store, &map, true).await?;
        report.rewritten_rows = preview.0;
        report.rows_updated = preview.1;
        report
            .notes
            .push("dry-run: no files or database rows were changed".to_string());
        return Ok(report);
    }

    for alias in &aliases {
        if alias.alias_name == alias.stored_name || !is_hashed_category(&alias.category) {
            continue;
        }
        let src = object_path(storage, &alias.category, &alias.stored_name)?;
        if !src.is_file() {
            report.notes.push(format!(
                "missing stored object {}/{} for alias {}",
                alias.category, alias.stored_name, alias.alias_name
            ));
            continue;
        }
        let dest = object_path(storage, &alias.category, &alias.alias_name)?;
        let (hash, _) = sha256_path(&src)?;
        copy_verified(&src, &dest, &hash)?;
    }

    let map = store.reverse_alias_rewrite_map().await?;
    let rewrite = rewrite_database(store, &map, true).await?;
    report.rewritten_rows = rewrite.0;
    report.rows_updated = rewrite.1;

    // After aliases exist again as real files, hashed copies that are not
    // themselves aliases can be removed so a previous release lists familiar names.
    for alias in &aliases {
        if !is_hashed_category(&alias.category) {
            continue;
        }
        if alias.alias_name == alias.stored_name {
            continue;
        }
        let still_aliased = store
            .media_alias(&alias.category, &alias.stored_name)
            .await?
            .is_some();
        if still_aliased {
            continue;
        }
        let hashed_path = object_path(storage, &alias.category, &alias.stored_name)?;
        if hashed_path.is_file() {
            let alias_path = object_path(storage, &alias.category, &alias.alias_name)?;
            if alias_path.is_file() {
                let _ = fs::remove_file(&hashed_path);
            }
        }
    }

    crate::pg_notify::invalidate_all().await;
    let report_json = serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_string());
    store
        .record_media_migration(HASH_MIGRATION_REVERSE_STEP, &report_json)
        .await?;
    store.delete_media_migration(HASH_MIGRATION_STEP).await?;
    Ok(report)
}

struct FilePlan {
    copies: Vec<PlannedCopy>,
    hashed_files: Vec<String>,
    aliases: Vec<String>,
    deduped: Vec<String>,
    trash: Vec<PlannedTrash>,
    trash_recorded: Vec<String>,
}

struct PlannedCopy {
    category: String,
    old_name: String,
    stored_name: String,
    sha256: String,
    size: u64,
    display_name: String,
}

struct PlannedTrash {
    trash_id: String,
    category: String,
    original_name: String,
    stored_name: String,
    sha256: String,
    size: u64,
    source_name: String,
}

impl FilePlan {
    fn alias_map(&self) -> AliasMap {
        let mut map = AliasMap::new();
        for copy in &self.copies {
            if copy.old_name != copy.stored_name {
                map.insert(
                    (copy.category.clone(), copy.old_name.clone()),
                    copy.stored_name.clone(),
                );
            }
        }
        map
    }
}

fn plan_forward(storage: &LocalFsStorage) -> Result<FilePlan, String> {
    let mut plan = FilePlan {
        copies: Vec::new(),
        hashed_files: Vec::new(),
        aliases: Vec::new(),
        deduped: Vec::new(),
        trash: Vec::new(),
        trash_recorded: Vec::new(),
    };
    let mut seen_objects: HashSet<(String, String)> = HashSet::new();

    for category in HASHED_MEDIA_CATEGORIES {
        if !storage.category_exists(category) {
            continue;
        }
        let entries = storage
            .scan_category(category)
            .map_err(|error| error.to_string())?;
        for entry in entries {
            if !entry.is_file || entry.name.starts_with('.') {
                continue;
            }
            let path = object_path(storage, category, &entry.name)?;
            let (sha256, size) = sha256_path(&path)?;
            let ext = extension_of(&entry.name);
            let stored_name = hashed_stored_name(&sha256, ext);
            let key = ((*category).to_string(), stored_name.clone());
            if !seen_objects.insert(key) {
                plan.deduped
                    .push(format!("{category}/{} -> {stored_name}", entry.name));
            }
            plan.hashed_files
                .push(format!("{category}/{} -> {stored_name}", entry.name));
            if entry.name != stored_name {
                plan.aliases
                    .push(format!("{category}/{} -> {stored_name}", entry.name));
            }
            plan.copies.push(PlannedCopy {
                category: (*category).to_string(),
                old_name: entry.name.clone(),
                stored_name,
                sha256,
                size,
                display_name: entry.name,
            });
        }
    }

    if storage.trash_exists() {
        let trash_entries = storage
            .scan_trash_dirents()
            .map_err(|error| error.to_string())?;
        for entry in trash_entries {
            if !entry.is_file {
                continue;
            }
            let original_name = trash_original_name(&entry.name);
            let category = guess_trash_category(&original_name).to_string();
            if !is_hashed_category(&category) && category != "other" {
                continue;
            }
            let trash_path = storage.trash_root().join(&entry.name);
            let (sha256, size) = sha256_path(&trash_path)?;
            let ext = extension_of(&original_name);
            let stored_name = hashed_stored_name(&sha256, ext);
            let category = if is_hashed_category(&category) {
                category
            } else {
                "misc".to_string()
            };
            plan.trash_recorded
                .push(format!("{} ({category}/{original_name})", entry.name));
            plan.trash.push(PlannedTrash {
                trash_id: entry.name,
                category,
                original_name,
                stored_name,
                sha256,
                size,
                source_name: String::new(),
            });
        }
    }
    Ok(plan)
}

async fn apply_file_plan(
    store: &PostgresStore,
    storage: &LocalFsStorage,
    plan: &FilePlan,
) -> Result<(), String> {
    for copy in &plan.copies {
        storage
            .ensure_category(&copy.category)
            .map_err(|error| error.to_string())?;
        let src = object_path(storage, &copy.category, &copy.old_name)?;
        let dest = object_path(storage, &copy.category, &copy.stored_name)?;
        if copy.old_name != copy.stored_name {
            copy_verified(&src, &dest, &copy.sha256)?;
        } else {
            let (hash, _) = sha256_path(&src)?;
            if hash != copy.sha256 {
                return Err(format!(
                    "hashed filename {}/{} does not match its content",
                    copy.category, copy.old_name
                ));
            }
        }
        store
            .upsert_media_object(&MediaObject {
                category: copy.category.clone(),
                stored_name: copy.stored_name.clone(),
                sha256: copy.sha256.clone(),
                size_bytes: copy.size as i64,
                content_type: crate::media_catalog::content_type_for_ext(extension_of(
                    &copy.stored_name,
                ))
                .map(str::to_string),
                created_at: now_rfc3339(),
            })
            .await?;
        store
            .upsert_media_alias(&MediaAlias {
                category: copy.category.clone(),
                alias_name: copy.old_name.clone(),
                stored_name: copy.stored_name.clone(),
                display_name: Some(copy.display_name.clone()),
                created_at: now_rfc3339(),
            })
            .await?;
        if copy.old_name != copy.stored_name {
            store
                .upsert_media_alias(&MediaAlias {
                    category: copy.category.clone(),
                    alias_name: copy.stored_name.clone(),
                    stored_name: copy.stored_name.clone(),
                    display_name: Some(copy.display_name.clone()),
                    created_at: now_rfc3339(),
                })
                .await?;
        }
    }

    for trash in &plan.trash {
        storage
            .ensure_category(&trash.category)
            .map_err(|error| error.to_string())?;
        let src = storage.trash_root().join(&trash.trash_id);
        let dest = object_path(storage, &trash.category, &trash.stored_name)?;
        copy_verified(&src, &dest, &trash.sha256)?;
        store
            .upsert_media_object(&MediaObject {
                category: trash.category.clone(),
                stored_name: trash.stored_name.clone(),
                sha256: trash.sha256.clone(),
                size_bytes: trash.size as i64,
                content_type: crate::media_catalog::content_type_for_ext(extension_of(
                    &trash.stored_name,
                ))
                .map(str::to_string),
                created_at: now_rfc3339(),
            })
            .await?;
        store
            .insert_media_trash(&MediaTrash {
                trash_id: trash.trash_id.clone(),
                category: trash.category.clone(),
                original_name: trash.original_name.clone(),
                stored_name: trash.stored_name.clone(),
                deleted_at: now_rfc3339(),
            })
            .await?;
        let _ = &trash.source_name;
    }
    Ok(())
}

async fn record_fonts_and_internal(
    store: &PostgresStore,
    storage: &LocalFsStorage,
    report: &mut HashMigrateReport,
) -> Result<(), String> {
    if storage.category_exists("fonts") {
        let entries = storage
            .scan_category("fonts")
            .map_err(|error| error.to_string())?;
        for entry in entries {
            if !entry.is_file || entry.name.starts_with('.') {
                continue;
            }
            let path = object_path(storage, "fonts", &entry.name)?;
            let (sha256, size) = sha256_path(&path)?;
            store
                .upsert_media_object(&MediaObject {
                    category: "fonts".to_string(),
                    stored_name: entry.name.clone(),
                    sha256,
                    size_bytes: size as i64,
                    content_type: Some("font/woff2".to_string()),
                    created_at: now_rfc3339(),
                })
                .await?;
            store
                .upsert_media_alias(&MediaAlias {
                    category: "fonts".to_string(),
                    alias_name: entry.name.clone(),
                    stored_name: entry.name.clone(),
                    display_name: Some(entry.name.clone()),
                    created_at: now_rfc3339(),
                })
                .await?;
        }
        report
            .notes
            .push("fonts kept their existing filenames".to_string());
    }
    report
        .notes
        .push("google-fonts-cache and print-jobs files were left unchanged".to_string());
    Ok(())
}

async fn preview_rewrite(
    store: &PostgresStore,
    map: &AliasMap,
    reverse: bool,
) -> Result<(Vec<String>, u64), String> {
    rewrite_database_inner(store, map, reverse, true).await
}

async fn rewrite_database(
    store: &PostgresStore,
    map: &AliasMap,
    reverse: bool,
) -> Result<(Vec<String>, u64), String> {
    rewrite_database_inner(store, map, reverse, false).await
}

async fn rewrite_database_inner(
    store: &PostgresStore,
    map: &AliasMap,
    reverse: bool,
    dry_run: bool,
) -> Result<(Vec<String>, u64), String> {
    let mut client = store.db().await?;
    let tx = client
        .transaction()
        .await
        .map_err(|error| format!("begin media rewrite: {error}"))?;
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended('screentra.media_hash_migration', 0))",
        &[],
    )
    .await
    .map_err(|error| format!("lock media rewrite: {error}"))?;

    let mut rewritten = Vec::new();
    let mut rows_updated = 0u64;

    for column in JSON_COLUMNS {
        if !table_exists(&tx, column.table).await? {
            continue;
        }
        let sql = format!(
            "SELECT {}, {} FROM {} WHERE {} LIKE '%/uploads/%'",
            column.key_expr, column.column, column.table, column.column
        );
        let rows = tx
            .query(&sql, &[])
            .await
            .map_err(|error| format!("scan {}.{}: {error}", column.table, column.column))?;
        for row in rows {
            let key: String = row.get(0);
            let value: String = row.get(1);
            let (next, changed) = rewrite_json_text(&value, map);
            if !changed {
                continue;
            }
            rewritten.push(format!("{}.{} {key}", column.table, column.column));
            if column.defensive {
                rewritten.push(format!(
                    "defensive match in {}.{}",
                    column.table, column.column
                ));
            }
            if !dry_run {
                let update = format!(
                    "UPDATE {} SET {}=$1 WHERE {}",
                    column.table, column.column, column.key_predicate
                );
                let count = tx.execute(&update, &[&next, &key]).await.map_err(|error| {
                    format!("update {}.{} {key}: {error}", column.table, column.column)
                })?;
                rows_updated = rows_updated.saturating_add(count);
            } else {
                rows_updated = rows_updated.saturating_add(1);
            }
        }
    }

    if table_exists(&tx, "widget_preset_assets").await? {
        let rows = tx
            .query(
                "SELECT id, url FROM widget_preset_assets WHERE url LIKE '%/uploads/%'",
                &[],
            )
            .await
            .map_err(|error| format!("scan widget_preset_assets.url: {error}"))?;
        for row in rows {
            let id: String = row.get(0);
            let url: String = row.get(1);
            let next = rewrite_upload_urls_in_str(&url, map);
            if next == url {
                continue;
            }
            rewritten.push(format!("widget_preset_assets.url {id}"));
            if !dry_run {
                let count = tx
                    .execute(
                        "UPDATE widget_preset_assets SET url=$1 WHERE id=$2",
                        &[&next, &id],
                    )
                    .await
                    .map_err(|error| format!("update widget_preset_assets {id}: {error}"))?;
                rows_updated = rows_updated.saturating_add(count);
            } else {
                rows_updated = rows_updated.saturating_add(1);
            }
        }
    }

    let _ = reverse;
    if dry_run {
        tx.rollback()
            .await
            .map_err(|error| format!("rollback media rewrite preview: {error}"))?;
    } else {
        tx.commit()
            .await
            .map_err(|error| format!("commit media rewrite: {error}"))?;
    }
    Ok((rewritten, rows_updated))
}

async fn table_exists(tx: &tokio_postgres::Transaction<'_>, table: &str) -> Result<bool, String> {
    let row = tx
        .query_one(
            "SELECT EXISTS (
                SELECT 1 FROM information_schema.tables
                WHERE table_schema = current_schema() AND table_name = $1
             )",
            &[&table],
        )
        .await
        .map_err(|error| format!("check table {table}: {error}"))?;
    Ok(row.get(0))
}

pub async fn verify_references(
    store: &PostgresStore,
    storage: &LocalFsStorage,
) -> Result<Vec<String>, String> {
    let mut dangling = Vec::new();
    let client = store.db().await?;
    for column in JSON_COLUMNS {
        let exists: bool = client
            .query_one(
                "SELECT EXISTS (
                    SELECT 1 FROM information_schema.tables
                    WHERE table_schema = current_schema() AND table_name = $1
                 )",
                &[&column.table],
            )
            .await
            .map_err(|error| format!("check table {}: {error}", column.table))?
            .get(0);
        if !exists {
            continue;
        }
        let sql = format!(
            "SELECT {}, {} FROM {} WHERE {} LIKE '%/uploads/%'",
            column.key_expr, column.column, column.table, column.column
        );
        let rows = client
            .query(&sql, &[])
            .await
            .map_err(|error| format!("verify {}.{}: {error}", column.table, column.column))?;
        for row in rows {
            let key: String = row.get(0);
            let value: String = row.get(1);
            for (category, name) in collect_upload_refs_from_json_text(&value) {
                if !reference_resolves(store, storage, &category, &name).await? {
                    dangling.push(format!(
                        "{}.{} {key}: /uploads/{category}/{name}",
                        column.table, column.column
                    ));
                }
            }
        }
    }
    let rows = client
        .query(
            "SELECT id, url FROM widget_preset_assets WHERE url LIKE '%/uploads/%'",
            &[],
        )
        .await
        .map_err(|error| format!("verify widget_preset_assets.url: {error}"))?;
    for row in rows {
        let id: String = row.get(0);
        let url: String = row.get(1);
        for (category, name) in collect_upload_refs(&url) {
            if !reference_resolves(store, storage, &category, &name).await? {
                dangling.push(format!(
                    "widget_preset_assets.url {id}: /uploads/{category}/{name}"
                ));
            }
        }
    }
    dangling.sort();
    dangling.dedup();
    Ok(dangling)
}

async fn reference_resolves(
    store: &PostgresStore,
    storage: &LocalFsStorage,
    category: &str,
    name: &str,
) -> Result<bool, String> {
    if !is_hashed_category(category)
        && category != "fonts"
        && category != "google-fonts-cache"
        && category != "print-jobs"
    {
        return Ok(true);
    }
    if storage.exists(category, name) {
        return Ok(true);
    }
    if store.media_alias(category, name).await?.is_some() {
        return Ok(true);
    }
    if store.media_object(category, name).await?.is_some() {
        return Ok(storage.exists(category, name));
    }
    Ok(false)
}

async fn remove_old_unhashed_names(
    storage: &LocalFsStorage,
    store: &PostgresStore,
) -> Result<Vec<String>, String> {
    let mut removed = Vec::new();
    for category in HASHED_MEDIA_CATEGORIES {
        if !storage.category_exists(category) {
            continue;
        }
        let aliases = store.list_media_aliases(category).await?;
        let entries = storage
            .scan_category(category)
            .map_err(|error| error.to_string())?;
        for entry in entries {
            if !entry.is_file || entry.name.starts_with('.') {
                continue;
            }
            if is_hashed_stored_name(&entry.name) {
                continue;
            }
            let Some(alias) = aliases.iter().find(|alias| alias.alias_name == entry.name) else {
                continue;
            };
            if alias.stored_name == entry.name {
                continue;
            }
            if !storage.exists(category, &alias.stored_name) {
                return Err(format!(
                    "refusing to remove {category}/{} because hashed object {} is missing",
                    entry.name, alias.stored_name
                ));
            }
            storage
                .delete(category, &entry.name)
                .map_err(|error| error.to_string())?;
            removed.push(format!("{category}/{}", entry.name));
        }
    }
    Ok(removed)
}

fn trash_original_name(trash_id: &str) -> String {
    trash_id
        .splitn(4, '_')
        .nth(3)
        .unwrap_or(trash_id)
        .to_string()
}

fn guess_trash_category(original_name: &str) -> &'static str {
    if original_name.ends_with(".mp4")
        || original_name.ends_with(".webm")
        || original_name.ends_with(".mov")
    {
        "videos"
    } else if original_name.ends_with(".png")
        || original_name.ends_with(".jpg")
        || original_name.ends_with(".jpeg")
        || original_name.ends_with(".gif")
        || original_name.ends_with(".webp")
    {
        "images"
    } else if original_name.ends_with(".ttf")
        || original_name.ends_with(".otf")
        || original_name.ends_with(".woff")
        || original_name.ends_with(".woff2")
    {
        "fonts"
    } else {
        "other"
    }
}

pub async fn note_startup_hash_state(store: &PostgresStore) {
    match crate::media_catalog::hash_migration_completed(store).await {
        Ok(true) => {}
        Ok(false) => {
            if crate::media_catalog::unhashed_media_present().await {
                log::info!(
                    "existing media is not content-hashed yet; stop the service and run screentra-cast --migrate-media-hashes (add --dry-run to preview). New uploads are stored by content hash immediately."
                );
            }
        }
        Err(error) => {
            log::warn!("could not read media hash migration state: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_catalog::sha256_bytes;
    use std::path::PathBuf;

    struct Fixture {
        root: PathBuf,
        data: PathBuf,
        store: std::sync::Arc<PostgresStore>,
        old_data_dir: Option<std::ffi::OsString>,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl Fixture {
        async fn new() -> Self {
            let guard = crate::PROCESS_ENV_TEST_LOCK
                .get_or_init(|| std::sync::Mutex::new(()))
                .lock()
                .unwrap();
            let root = std::env::temp_dir()
                .join(format!("screentra-hash-migrate-{}", uuid::Uuid::new_v4()));
            let data = root.join("data");
            fs::create_dir_all(data.join("uploads/images")).unwrap();
            fs::create_dir_all(data.join("uploads/videos")).unwrap();
            fs::create_dir_all(data.join("uploads/fonts")).unwrap();
            fs::create_dir_all(data.join("uploads/google-fonts-cache")).unwrap();
            fs::create_dir_all(data.join("uploads/print-jobs")).unwrap();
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

        fn write_upload(&self, category: &str, name: &str, bytes: &[u8]) {
            let dir = self.data.join("uploads").join(category);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(name), bytes).unwrap();
        }
    }

    impl Drop for Fixture {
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
    async fn migration_0029_creates_media_tables() {
        let store = crate::test_db::store().await;
        let client = store.client_for_tests().await;
        for table in [
            "media_objects",
            "media_aliases",
            "media_trash",
            "media_migrations",
        ] {
            let exists: bool = client
                .query_one(
                    "SELECT EXISTS (
                        SELECT 1 FROM information_schema.tables
                        WHERE table_schema = current_schema() AND table_name = $1
                     )",
                    &[&table],
                )
                .await
                .unwrap()
                .get(0);
            assert!(exists, "{table} missing");
        }
        let versions: Vec<String> = client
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
            .any(|version| version == "0029_media_objects"));
    }

    #[tokio::test]
    async fn dry_run_does_not_rename_or_rewrite() {
        let fixture = Fixture::new().await;
        fixture.write_upload("images", "logo.png", b"png-bytes");
        fixture
            .store
            .db()
            .await
            .unwrap()
            .execute(
                "INSERT INTO layouts (id, name, created_at, updated_at) VALUES ('lay1', 'L', 't0', 't0')",
                &[],
            )
            .await
            .unwrap();
        fixture
            .store
            .db()
            .await
            .unwrap()
            .execute(
                "INSERT INTO widgets (id, layout_id, widget_type, x, y, w, h, props)
                 VALUES ('w1', 'lay1', 'image', 0, 0, 1, 1, $1)",
                &[&r#"{"url":"/uploads/images/logo.png"}"#],
            )
            .await
            .unwrap();

        let report = migrate(&fixture.store, &default_storage(), true, false)
            .await
            .unwrap();
        assert!(report.dry_run);
        assert!(fixture.data.join("uploads/images/logo.png").is_file());
        let hash = sha256_bytes(b"png-bytes");
        assert!(!fixture
            .data
            .join(format!("uploads/images/{hash}.png"))
            .is_file());
        let props: String = fixture
            .store
            .db()
            .await
            .unwrap()
            .query_one("SELECT props FROM widgets WHERE id='w1'", &[])
            .await
            .unwrap()
            .get(0);
        assert!(props.contains("/uploads/images/logo.png"));
        assert!(fixture
            .store
            .media_migration_report(HASH_MIGRATION_STEP)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn forward_migration_hashes_rewrites_and_is_idempotent() {
        let fixture = Fixture::new().await;
        fixture.write_upload("images", "logo.png", b"same-bytes");
        fixture.write_upload("images", "copy.png", b"same-bytes");
        fixture.write_upload("fonts", "roboto-400.woff2", b"font-bytes");
        fixture.write_upload("google-fonts-cache", "lato-400.woff2", b"cache-bytes");
        fixture.write_upload("print-jobs", "job-1.png", b"print-bytes");
        fs::write(
            fixture.data.join("trash/20200101_000000_000000_old.png"),
            b"trashed-bytes",
        )
        .unwrap();

        let client = fixture.store.db().await.unwrap();
        client
            .execute(
                "INSERT INTO layouts (id, name, created_at, updated_at) VALUES ('lay1', 'L', 'created', 'keep-me')",
                &[],
            )
            .await
            .unwrap();
        client
            .execute(
                "INSERT INTO widgets (id, layout_id, widget_type, x, y, w, h, props)
                 VALUES ('w1', 'lay1', 'image', 0, 0, 1, 1, $1)",
                &[&r#"{"url":"/uploads/images/logo.png","css":"url(/uploads/images/copy.png)"}"#],
            )
            .await
            .unwrap();
        client
            .execute(
                "INSERT INTO layout_revisions (layout_id, revision, snapshot, created_at)
                 VALUES ('lay1', 1, $1, 'created')",
                &[&r#"{"widgets":[{"props":{"url":"/uploads/images/logo.png"}}]}"#],
            )
            .await
            .unwrap();
        client
            .execute(
                "INSERT INTO templates (id, name, category, is_builtin, layout_json, created_at)
                 VALUES ('tpl1', 'T', 'general', false, $1, 'created')",
                &[&r#"{"widgets":[{"props":{"url":"/uploads/images/logo.png"}}]}"#],
            )
            .await
            .unwrap();
        client
            .execute(
                "INSERT INTO widget_presets (id, name, widget_type, props_json, created_at, updated_at)
                 VALUES ('pre1', 'P', 'weather', $1, 'created', 'created')",
                &[&r#"{"custom_icons":{"0":"/uploads/images/logo.png"}}"#],
            )
            .await
            .unwrap();
        client
            .execute(
                "INSERT INTO widget_preset_assets (id, preset_id, kind, key, url)
                 VALUES ('asset1', 'pre1', 'weather_icon', '0', '/uploads/images/logo.png')",
                &[],
            )
            .await
            .unwrap();
        drop(client);

        let report = migrate(&fixture.store, &default_storage(), false, false)
            .await
            .unwrap();
        assert!(!report.has_dangling(), "{:?}", report.dangling);
        let hash = sha256_bytes(b"same-bytes");
        let stored = format!("{hash}.png");
        assert!(fixture.data.join("uploads/images").join(&stored).is_file());
        assert!(!fixture.data.join("uploads/images/logo.png").is_file());
        assert!(!fixture.data.join("uploads/images/copy.png").is_file());
        assert!(fixture
            .data
            .join("uploads/fonts/roboto-400.woff2")
            .is_file());
        assert!(fixture
            .data
            .join("uploads/google-fonts-cache/lato-400.woff2")
            .is_file());
        assert!(fixture.data.join("uploads/print-jobs/job-1.png").is_file());

        let alias = fixture
            .store
            .media_alias("images", "logo.png")
            .await
            .unwrap()
            .expect("alias");
        assert_eq!(alias.stored_name, stored);

        let client = fixture.store.db().await.unwrap();
        let props: String = client
            .query_one("SELECT props FROM widgets WHERE id='w1'", &[])
            .await
            .unwrap()
            .get(0);
        assert!(props.contains(&format!("/uploads/images/{stored}")));
        assert!(!props.contains("/uploads/images/logo.png"));
        let updated_at: String = client
            .query_one("SELECT updated_at FROM layouts WHERE id='lay1'", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(updated_at, "keep-me");
        let revisions: i64 = client
            .query_one(
                "SELECT COUNT(*) FROM layout_revisions WHERE layout_id='lay1'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(revisions, 1);
        let url: String = client
            .query_one(
                "SELECT url FROM widget_preset_assets WHERE id='asset1'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(url, format!("/uploads/images/{stored}"));
        drop(client);

        let trash = fixture
            .store
            .media_trash("20200101_000000_000000_old.png")
            .await
            .unwrap()
            .expect("trash row");
        assert_eq!(trash.original_name, "old.png");
        assert_eq!(trash.category, "images");

        let second = migrate(&fixture.store, &default_storage(), false, false)
            .await
            .unwrap();
        assert_eq!(second.rows_updated, 0);
        assert!(!second.has_dangling());
    }

    #[tokio::test]
    async fn reverse_restores_alias_filenames_and_urls() {
        let fixture = Fixture::new().await;
        fixture.write_upload("images", "logo.png", b"png-bytes");
        fixture
            .store
            .db()
            .await
            .unwrap()
            .execute(
                "INSERT INTO layouts (id, name, created_at, updated_at) VALUES ('lay1', 'L', 't0', 't0')",
                &[],
            )
            .await
            .unwrap();
        fixture
            .store
            .db()
            .await
            .unwrap()
            .execute(
                "INSERT INTO widgets (id, layout_id, widget_type, x, y, w, h, props)
                 VALUES ('w1', 'lay1', 'image', 0, 0, 1, 1, $1)",
                &[&r#"{"url":"/uploads/images/logo.png"}"#],
            )
            .await
            .unwrap();
        migrate(&fixture.store, &default_storage(), false, false)
            .await
            .unwrap();
        let hash = sha256_bytes(b"png-bytes");
        assert!(!fixture.data.join("uploads/images/logo.png").is_file());

        let dry = migrate(&fixture.store, &default_storage(), true, true)
            .await
            .unwrap();
        assert!(dry.dry_run && dry.reverse);
        assert!(!fixture.data.join("uploads/images/logo.png").is_file());

        migrate(&fixture.store, &default_storage(), false, true)
            .await
            .unwrap();
        assert_eq!(
            fs::read(fixture.data.join("uploads/images/logo.png")).unwrap(),
            b"png-bytes"
        );
        let props: String = fixture
            .store
            .db()
            .await
            .unwrap()
            .query_one("SELECT props FROM widgets WHERE id='w1'", &[])
            .await
            .unwrap()
            .get(0);
        assert!(props.contains("/uploads/images/logo.png"));
        assert!(!props.contains(&hash));
    }

    #[tokio::test]
    async fn verification_reports_dangling_upload_references() {
        let fixture = Fixture::new().await;
        fixture
            .store
            .db()
            .await
            .unwrap()
            .execute(
                "INSERT INTO layouts (id, name, created_at, updated_at) VALUES ('lay1', 'L', 't0', 't0')",
                &[],
            )
            .await
            .unwrap();
        fixture
            .store
            .db()
            .await
            .unwrap()
            .execute(
                "INSERT INTO widgets (id, layout_id, widget_type, x, y, w, h, props)
                 VALUES ('w1', 'lay1', 'image', 0, 0, 1, 1, $1)",
                &[&r#"{"url":"/uploads/images/missing.png"}"#],
            )
            .await
            .unwrap();
        let dangling = verify_references(&fixture.store, &default_storage())
            .await
            .unwrap();
        assert!(
            dangling
                .iter()
                .any(|item| item.contains("/uploads/images/missing.png")),
            "{dangling:?}"
        );
    }
}
