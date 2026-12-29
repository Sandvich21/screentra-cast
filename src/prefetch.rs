//! Server-side media prefetch manifests computed from schedules.
//!
//! Each display gets the images and videos referenced by layouts that will be
//! active over a configurable lookahead window, plus the currently active
//! layout. Assets are deduped by SHA-256. Players read the optional fields
//! from display/client config; older clients ignore them.

use chrono::{DateTime, Datelike, Duration, Local, NaiveTime, TimeZone, Timelike, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::api::ClientRepository;
use crate::models::{Layout, LayoutSetWithItems};
use crate::schedule::ScheduleEntry;
use crate::storage::{ByteRange, StorageError};

pub const SETTINGS_KEY: &str = "prefetch_settings";
pub const DEFAULT_LOOKAHEAD_HOURS: u32 = 24;
pub const MIN_LOOKAHEAD_HOURS: u32 = 1;
pub const MAX_LOOKAHEAD_HOURS: u32 = 72;
pub const DEFAULT_QUIET_MBPS: f64 = 8.0;
pub const DEFAULT_NORMAL_MBPS: f64 = 2.0;
pub const BY_HASH_PREFIX: &str = "/media/by-hash/";

const PREFETCH_CATEGORIES: &[&str] = &["images", "videos"];

/// Global prefetch and quiet-window settings stored in `server_runtime_state`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrefetchSettings {
    pub lookahead_hours: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_end: Option<String>,
    pub quiet_mbps: f64,
    pub normal_mbps: f64,
}

impl Default for PrefetchSettings {
    fn default() -> Self {
        Self {
            lookahead_hours: DEFAULT_LOOKAHEAD_HOURS,
            quiet_start: None,
            quiet_end: None,
            quiet_mbps: DEFAULT_QUIET_MBPS,
            normal_mbps: DEFAULT_NORMAL_MBPS,
        }
    }
}

impl PrefetchSettings {
    pub fn normalize(mut self) -> Self {
        self.lookahead_hours = self
            .lookahead_hours
            .clamp(MIN_LOOKAHEAD_HOURS, MAX_LOOKAHEAD_HOURS);
        self.quiet_start = normalize_hhmm(self.quiet_start.as_deref());
        self.quiet_end = normalize_hhmm(self.quiet_end.as_deref());
        if self.quiet_start.is_none() || self.quiet_end.is_none() {
            self.quiet_start = None;
            self.quiet_end = None;
        }
        self.quiet_mbps = clamp_mbps(self.quiet_mbps, DEFAULT_QUIET_MBPS);
        self.normal_mbps = clamp_mbps(self.normal_mbps, DEFAULT_NORMAL_MBPS);
        self
    }

    pub fn lookahead(&self) -> Duration {
        Duration::hours(i64::from(self.lookahead_hours))
    }
}

/// One hashed media object a display should fetch ahead of time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrefetchAsset {
    pub sha256: String,
    pub url: String,
    pub size: u64,
    pub needed_by: String,
    pub mime: String,
    /// Original `/uploads/<category>/<name>` path so players can map layout URLs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}

/// Latest player staging report stored on `clients.prefetch_status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrefetchClientStatus {
    pub ready: u64,
    pub total: u64,
    pub bytes_ready: u64,
    pub bytes_total: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub cache_bytes: u64,
    pub quota_bytes: u64,
}

/// Quiet-window policy included with the manifest so players can throttle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrefetchQuietWindow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    pub quiet_mbps: f64,
    pub normal_mbps: f64,
}

/// Computed prefetch payload for one display.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrefetchManifest {
    pub prefetch_assets: Vec<PrefetchAsset>,
    pub prefetch_manifest_version: String,
    pub prefetch_lookahead_hours: u32,
    pub prefetch_quiet_window: PrefetchQuietWindow,
}

/// Read-only admin summary for one display.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrefetchDisplaySummary {
    pub display_index: i64,
    pub asset_count: usize,
    pub total_bytes: u64,
    pub next_needed_at: Option<String>,
    pub prefetch_manifest_version: String,
    pub staged_status: String,
}

/// In-memory inputs for window computation (unit tests and the live builder).
#[derive(Debug, Clone)]
pub struct WindowInputs {
    pub now: DateTime<Local>,
    pub lookahead: Duration,
    pub assigned: Option<String>,
    pub default_layout: Option<String>,
    pub schedules: Vec<ScheduleEntry>,
    pub layouts: HashMap<String, Layout>,
    pub sets_by_layout: HashMap<String, LayoutSetWithItems>,
    pub sets_by_id: HashMap<String, LayoutSetWithItems>,
    pub client_id: String,
    pub display_index: i64,
}

/// Layouts that will be on screen, with the earliest instant they become needed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutNeed {
    pub layout_id: String,
    pub needed_by: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeError {
    Unsatisfiable,
}

/// Accept only a 64-character hex digest. Anything else is treated as missing.
pub fn parse_sha256(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

pub fn by_hash_url(sha256: &str) -> String {
    format!("{BY_HASH_PREFIX}{sha256}")
}

pub fn is_by_hash_path(path: &str) -> bool {
    path.strip_prefix(BY_HASH_PREFIX)
        .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
}

/// Parse a single `Range: bytes=` header against a known object size.
pub fn parse_byte_range(header: Option<&str>, size: u64) -> Result<Option<ByteRange>, RangeError> {
    let Some(raw) = header.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let Some(spec) = raw.strip_prefix("bytes=") else {
        return Ok(None);
    };
    if spec.contains(',') {
        return Ok(None);
    }
    let Some((start_raw, end_raw)) = spec.split_once('-') else {
        return Ok(None);
    };
    if size == 0 {
        return Err(RangeError::Unsatisfiable);
    }
    if start_raw.is_empty() {
        let suffix: u64 = end_raw.parse().map_err(|_| RangeError::Unsatisfiable)?;
        if suffix == 0 {
            return Err(RangeError::Unsatisfiable);
        }
        let start = size.saturating_sub(suffix);
        return Ok(Some(ByteRange {
            start,
            end_inclusive: Some(size - 1),
        }));
    }
    let start: u64 = start_raw.parse().map_err(|_| RangeError::Unsatisfiable)?;
    if start >= size {
        return Err(RangeError::Unsatisfiable);
    }
    let end_inclusive = if end_raw.is_empty() {
        size - 1
    } else {
        let end: u64 = end_raw.parse().map_err(|_| RangeError::Unsatisfiable)?;
        if end < start {
            return Err(RangeError::Unsatisfiable);
        }
        end.min(size - 1)
    };
    Ok(Some(ByteRange {
        start,
        end_inclusive: Some(end_inclusive),
    }))
}

/// Walk schedule, expiry, and assignment state across the lookahead window.
pub fn layouts_needed_in_window(inputs: &WindowInputs) -> Vec<LayoutNeed> {
    let window_end = inputs.now + inputs.lookahead;
    let mut samples = collect_sample_times(inputs, window_end);
    samples.sort();
    samples.dedup();

    let mut assigned = inputs.assigned.clone();
    let mut needed: BTreeMap<String, DateTime<Utc>> = BTreeMap::new();

    for sample in samples {
        if sample > window_end {
            break;
        }
        let scheduled = scheduled_layout_at(inputs, sample);
        if let Some(layout_id) = scheduled.as_ref() {
            assigned = Some(layout_id.clone());
        }
        let active =
            resolve_active_layouts(inputs, sample, assigned.as_deref(), scheduled.as_deref());
        let needed_by = sample.with_timezone(&Utc);
        for layout_id in active {
            needed
                .entry(layout_id)
                .and_modify(|existing| {
                    if needed_by < *existing {
                        *existing = needed_by;
                    }
                })
                .or_insert(needed_by);
        }
    }

    needed
        .into_iter()
        .map(|(layout_id, needed_by)| LayoutNeed {
            layout_id,
            needed_by,
        })
        .collect()
}

/// Merge layout media into a sha256-deduped asset list.
pub fn dedupe_assets(mut assets: Vec<PrefetchAsset>) -> Vec<PrefetchAsset> {
    let mut by_hash: BTreeMap<String, PrefetchAsset> = BTreeMap::new();
    for asset in assets.drain(..) {
        match by_hash.get_mut(&asset.sha256) {
            Some(existing) => {
                if asset.needed_by < existing.needed_by {
                    existing.needed_by = asset.needed_by.clone();
                }
                merge_asset_paths(existing, &asset);
            }
            None => {
                by_hash.insert(asset.sha256.clone(), asset);
            }
        }
    }
    let mut out: Vec<PrefetchAsset> = by_hash.into_values().collect();
    out.sort_by(|left, right| {
        left.needed_by
            .cmp(&right.needed_by)
            .then_with(|| left.sha256.cmp(&right.sha256))
    });
    out
}

pub fn manifest_version(manifest: &PrefetchManifest) -> String {
    let canonical = serde_json::json!({
        "prefetch_assets": manifest.prefetch_assets,
        "prefetch_lookahead_hours": manifest.prefetch_lookahead_hours,
        "prefetch_quiet_window": manifest.prefetch_quiet_window,
    });
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn summarize_manifest(
    display_index: i64,
    manifest: &PrefetchManifest,
) -> PrefetchDisplaySummary {
    summarize_manifest_with_status(display_index, manifest, None)
}

pub fn summarize_manifest_with_status(
    display_index: i64,
    manifest: &PrefetchManifest,
    status: Option<&PrefetchClientStatus>,
) -> PrefetchDisplaySummary {
    let total_bytes = manifest
        .prefetch_assets
        .iter()
        .map(|asset| asset.size)
        .sum();
    let next_needed_at = manifest
        .prefetch_assets
        .iter()
        .map(|asset| asset.needed_by.clone())
        .min();
    PrefetchDisplaySummary {
        display_index,
        asset_count: manifest.prefetch_assets.len(),
        total_bytes,
        next_needed_at,
        prefetch_manifest_version: manifest.prefetch_manifest_version.clone(),
        staged_status: staged_status_label(status, manifest.prefetch_assets.len()),
    }
}

pub fn staged_status_label(status: Option<&PrefetchClientStatus>, fallback_total: usize) -> String {
    match status {
        Some(status) => format!(
            "{} of {} staged",
            status.ready,
            status.total.max(fallback_total as u64)
        ),
        None => "not reported yet".to_string(),
    }
}

pub fn parse_client_status(value: &serde_json::Value) -> Option<PrefetchClientStatus> {
    let object = value.as_object()?;
    let ready = json_u64(object.get("ready")?)?;
    let total = json_u64(object.get("total")?)?;
    let bytes_ready = json_u64(object.get("bytes_ready").unwrap_or(&serde_json::json!(0)))?;
    let bytes_total = json_u64(object.get("bytes_total").unwrap_or(&serde_json::json!(0)))?;
    let cache_bytes = json_u64(object.get("cache_bytes").unwrap_or(&serde_json::json!(0)))?;
    let quota_bytes = json_u64(object.get("quota_bytes").unwrap_or(&serde_json::json!(0)))?;
    let last_error = object
        .get("last_error")
        .and_then(|value| value.as_str())
        .map(|text| text.chars().take(400).collect::<String>())
        .filter(|text| !text.is_empty());
    Some(PrefetchClientStatus {
        ready,
        total,
        bytes_ready,
        bytes_total,
        last_error,
        cache_bytes,
        quota_bytes,
    })
}

pub async fn ingest_client_status(
    repository: &ClientRepository,
    client_id: &str,
    value: &serde_json::Value,
    now: &str,
) -> Result<(), String> {
    let Some(status) = parse_client_status(value) else {
        return Ok(());
    };
    let json = serde_json::to_string(&status).map_err(|error| error.to_string())?;
    repository
        .persist_client_prefetch_status(client_id, &json, now)
        .await
}

pub async fn load_client_status(
    repository: &ClientRepository,
    client_id: &str,
) -> Option<PrefetchClientStatus> {
    let rows = repository.list_client_prefetch_status().await.ok()?;
    let raw = rows
        .into_iter()
        .find(|(id, _)| id == client_id)
        .and_then(|(_, json)| json)?;
    serde_json::from_str::<PrefetchClientStatus>(&raw)
        .ok()
        .or_else(|| {
            serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|value| parse_client_status(&value))
        })
}

pub async fn attach_prefetch_status(
    repository: &ClientRepository,
    clients: &mut [crate::api::ConnectedClientInfo],
) {
    let Ok(rows) = repository.list_client_prefetch_status().await else {
        return;
    };
    let map: HashMap<_, _> = rows.into_iter().collect();
    for client in clients {
        if let Some(raw) = map.get(&client.id).and_then(|value| value.as_deref()) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) {
                if parse_client_status(&value).is_some() {
                    client.prefetch = Some(value);
                }
            }
        }
    }
}

fn json_u64(value: &serde_json::Value) -> Option<u64> {
    if let Some(number) = value.as_u64() {
        return Some(number);
    }
    if let Some(number) = value.as_i64() {
        return u64::try_from(number).ok();
    }
    value.as_f64().and_then(|number| {
        if number.is_finite() && number >= 0.0 {
            Some(number as u64)
        } else {
            None
        }
    })
}

fn merge_asset_paths(existing: &mut PrefetchAsset, incoming: &PrefetchAsset) {
    let mut paths = existing.paths.clone();
    if let Some(path) = existing.path.clone() {
        paths.push(path);
    }
    if let Some(path) = incoming.path.clone() {
        paths.push(path);
    }
    paths.extend(incoming.paths.iter().cloned());
    paths.sort();
    paths.dedup();
    existing.path = paths.first().cloned();
    existing.paths = paths;
}

fn upload_path(category: &str, name: &str) -> String {
    format!("/uploads/{category}/{name}")
}

pub async fn load_settings(repository: &ClientRepository) -> PrefetchSettings {
    match repository
        .postgres_store()
        .get_server_runtime_state(SETTINGS_KEY)
        .await
    {
        Ok(Some((json, _))) => serde_json::from_str::<PrefetchSettings>(&json)
            .unwrap_or_default()
            .normalize(),
        _ => PrefetchSettings::default(),
    }
}

pub async fn save_settings(
    repository: &ClientRepository,
    settings: PrefetchSettings,
) -> Result<PrefetchSettings, String> {
    let settings = settings.normalize();
    let json = serde_json::to_string(&settings).map_err(|error| error.to_string())?;
    repository
        .postgres_store()
        .put_server_runtime_state(SETTINGS_KEY, &json, &Utc::now().to_rfc3339())
        .await?;
    Ok(settings)
}

pub async fn build_display_manifest(
    repository: &ClientRepository,
    client_id: &str,
    display_index: i64,
) -> Result<PrefetchManifest, String> {
    let settings = load_settings(repository).await;
    let now = Local::now();
    let assigned = repository
        .get_display_config(client_id, display_index)
        .await?
        .0;
    let default_layout = repository.get_client_assignment(client_id).await?;
    let schedules = repository.list_schedules().await?;
    let mut layouts = HashMap::new();
    let mut sets_by_layout = HashMap::new();
    let mut sets_by_id = HashMap::new();

    let mut seed_ids: Vec<String> = Vec::new();
    if let Some(id) = assigned.clone().filter(|id| !id.is_empty()) {
        seed_ids.push(id);
    }
    if let Some(id) = default_layout.clone().filter(|id| !id.is_empty()) {
        seed_ids.push(id);
    }
    for schedule in &schedules {
        if !crate::schedule::schedule_targets_client_display(schedule, client_id, display_index) {
            continue;
        }
        if !schedule.layout_id.is_empty() {
            seed_ids.push(schedule.layout_id.clone());
        }
        if let Some(set_id) = schedule
            .layout_set_id
            .as_deref()
            .filter(|id| !id.is_empty())
        {
            if let Some(set) = repository.get_layout_set(set_id).await? {
                for entry in &set.items {
                    seed_ids.push(entry.layout_id.clone());
                }
                sets_by_id.insert(set.id.clone(), set);
            }
        }
    }

    seed_ids.sort();
    seed_ids.dedup();
    for id in &seed_ids {
        if let Some(layout) = load_layout(repository, id).await? {
            layouts.insert(id.clone(), layout);
        }
    }
    let set_lookup_ids: Vec<String> = layouts.keys().cloned().collect();
    if !set_lookup_ids.is_empty() {
        let sets = repository
            .get_layout_sets_for_layouts(&set_lookup_ids)
            .await?;
        for (layout_id, set) in sets {
            for entry in &set.items {
                if !layouts.contains_key(&entry.layout_id) {
                    if let Some(layout) = load_layout(repository, &entry.layout_id).await? {
                        layouts.insert(entry.layout_id.clone(), layout);
                    }
                }
            }
            sets_by_id
                .entry(set.id.clone())
                .or_insert_with(|| set.clone());
            sets_by_layout.insert(layout_id, set);
        }
    }

    let inputs = WindowInputs {
        now,
        lookahead: settings.lookahead(),
        assigned,
        default_layout,
        schedules,
        layouts,
        sets_by_layout,
        sets_by_id,
        client_id: client_id.to_string(),
        display_index,
    };
    let needs = layouts_needed_in_window(&inputs);
    let mut assets = Vec::new();
    for need in needs {
        let Some(layout) = inputs.layouts.get(&need.layout_id) else {
            continue;
        };
        let needed_by = crate::content_expiry::format_utc(need.needed_by);
        assets.extend(assets_from_layout(repository, layout, &needed_by).await?);
    }
    let prefetch_assets = dedupe_assets(assets);
    let mut manifest = PrefetchManifest {
        prefetch_assets,
        prefetch_manifest_version: String::new(),
        prefetch_lookahead_hours: settings.lookahead_hours,
        prefetch_quiet_window: PrefetchQuietWindow {
            start: settings.quiet_start.clone(),
            end: settings.quiet_end.clone(),
            quiet_mbps: settings.quiet_mbps,
            normal_mbps: settings.normal_mbps,
        },
    };
    manifest.prefetch_manifest_version = manifest_version(&manifest);
    Ok(manifest)
}

pub async fn insert_prefetch_fields(
    repository: &ClientRepository,
    client_id: &str,
    display_index: i64,
    payload: &mut serde_json::Value,
) -> Result<(), String> {
    let manifest = build_display_manifest(repository, client_id, display_index).await?;
    if let Some(object) = payload.as_object_mut() {
        object.insert(
            "prefetch_assets".to_string(),
            serde_json::to_value(&manifest.prefetch_assets).map_err(|error| error.to_string())?,
        );
        object.insert(
            "prefetch_manifest_version".to_string(),
            serde_json::Value::String(manifest.prefetch_manifest_version),
        );
        object.insert(
            "prefetch_lookahead_hours".to_string(),
            serde_json::json!(manifest.prefetch_lookahead_hours),
        );
        object.insert(
            "prefetch_quiet_window".to_string(),
            serde_json::to_value(&manifest.prefetch_quiet_window)
                .map_err(|error| error.to_string())?,
        );
    }
    Ok(())
}

pub async fn lookup_media_by_hash(
    repository: &ClientRepository,
    sha256: &str,
) -> Result<Option<crate::media_catalog::MediaObject>, String> {
    repository
        .postgres_store()
        .media_object_by_sha256(sha256)
        .await
}

pub fn open_hashed_media(
    object: &crate::media_catalog::MediaObject,
    range: Option<ByteRange>,
) -> Result<crate::storage::OpenedMedia, StorageError> {
    crate::storage::default_storage().open(&object.category, &object.stored_name, range)
}

fn normalize_hhmm(value: Option<&str>) -> Option<String> {
    let raw = value?.trim();
    if raw.is_empty() {
        return None;
    }
    NaiveTime::parse_from_str(raw, "%H:%M")
        .ok()
        .map(|time| time.format("%H:%M").to_string())
}

fn clamp_mbps(value: f64, fallback: f64) -> f64 {
    if !value.is_finite() || value <= 0.0 {
        fallback
    } else {
        value.clamp(0.1, 1000.0)
    }
}

async fn load_layout(repository: &ClientRepository, id: &str) -> Result<Option<Layout>, String> {
    if let Some(layout) = repository.get_published_layout(id).await? {
        return Ok(Some(layout));
    }
    repository.get_layout(id).await
}

async fn assets_from_layout(
    repository: &ClientRepository,
    layout: &Layout,
    needed_by: &str,
) -> Result<Vec<PrefetchAsset>, String> {
    let encoded = serde_json::to_string(layout).map_err(|error| error.to_string())?;
    let refs = crate::media_catalog::collect_upload_refs(&encoded);
    let mut assets = Vec::new();
    let mut seen = HashSet::new();
    for (category, name) in refs {
        if !PREFETCH_CATEGORIES.contains(&category.as_str()) {
            continue;
        }
        if let Some(asset) = resolve_prefetch_asset(repository, &category, &name, needed_by).await?
        {
            if seen.insert(asset.sha256.clone()) {
                assets.push(asset);
            }
        }
    }
    Ok(assets)
}

async fn resolve_prefetch_asset(
    repository: &ClientRepository,
    category: &str,
    name: &str,
    needed_by: &str,
) -> Result<Option<PrefetchAsset>, String> {
    let store = repository.postgres_store();
    let Some(resolved) = crate::media_catalog::resolve_upload_name(&store, category, name).await?
    else {
        return Ok(None);
    };
    if let Some(object) = store.media_object(category, &resolved.stored_name).await? {
        return Ok(Some(asset_from_object(
            &object,
            needed_by,
            Some(upload_path(category, name)),
        )));
    }
    let storage = crate::storage::default_storage();
    if !storage.exists(category, &resolved.stored_name) {
        return Ok(None);
    }
    let path = storage
        .contained_category_dir(category)
        .map_err(|error| error.to_string())?
        .join(&resolved.stored_name);
    let (sha256, size) = crate::media_catalog::sha256_path(&path)?;
    let mime = crate::media_catalog::content_type_for_ext(crate::media_catalog::extension_of(
        &resolved.stored_name,
    ))
    .unwrap_or("application/octet-stream")
    .to_string();
    let path = upload_path(category, name);
    Ok(Some(PrefetchAsset {
        url: by_hash_url(&sha256),
        sha256,
        size,
        needed_by: needed_by.to_string(),
        mime,
        path: Some(path.clone()),
        paths: vec![path],
    }))
}

fn asset_from_object(
    object: &crate::media_catalog::MediaObject,
    needed_by: &str,
    path: Option<String>,
) -> PrefetchAsset {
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
    let paths = path.clone().into_iter().collect();
    PrefetchAsset {
        sha256: object.sha256.clone(),
        url: by_hash_url(&object.sha256),
        size: object.size_bytes.max(0) as u64,
        needed_by: needed_by.to_string(),
        mime,
        path,
        paths,
    }
}

fn collect_sample_times(
    inputs: &WindowInputs,
    window_end: DateTime<Local>,
) -> Vec<DateTime<Local>> {
    let mut samples = vec![inputs.now];
    let mut day = inputs.now.date_naive() - Duration::days(1);
    let last_day = window_end.date_naive() + Duration::days(1);
    while day <= last_day {
        if let Some(midnight) = local_datetime(day, NaiveTime::from_hms_opt(0, 0, 0).unwrap()) {
            if midnight >= inputs.now && midnight <= window_end {
                samples.push(midnight);
            }
        }
        for schedule in &inputs.schedules {
            if !crate::schedule::schedule_targets_client_display(
                schedule,
                &inputs.client_id,
                inputs.display_index,
            ) {
                continue;
            }
            for stamp in schedule_boundary_times(schedule, day) {
                if stamp >= inputs.now && stamp <= window_end {
                    samples.push(stamp);
                }
            }
        }
        day += Duration::days(1);
    }
    for layout in inputs.layouts.values() {
        push_bound(
            &mut samples,
            layout.publish_at.as_deref(),
            inputs.now,
            window_end,
        );
        push_bound(
            &mut samples,
            layout.expires_at.as_deref(),
            inputs.now,
            window_end,
        );
    }
    for set in inputs
        .sets_by_layout
        .values()
        .chain(inputs.sets_by_id.values())
    {
        for entry in &set.items {
            push_bound(
                &mut samples,
                entry.publish_at.as_deref(),
                inputs.now,
                window_end,
            );
            push_bound(
                &mut samples,
                entry.expires_at.as_deref(),
                inputs.now,
                window_end,
            );
        }
    }
    samples
}

fn push_bound(
    samples: &mut Vec<DateTime<Local>>,
    raw: Option<&str>,
    now: DateTime<Local>,
    window_end: DateTime<Local>,
) {
    let Some(raw) = raw else {
        return;
    };
    let Ok(utc) = crate::content_expiry::parse_timestamp_utc(raw) else {
        return;
    };
    let local = utc.with_timezone(&Local);
    if local >= now && local <= window_end {
        samples.push(local);
    }
}

fn schedule_boundary_times(
    schedule: &ScheduleEntry,
    day: chrono::NaiveDate,
) -> Vec<DateTime<Local>> {
    let mut out = Vec::new();
    let windows = if schedule.day_windows.is_empty() {
        vec![(schedule.start_time.clone(), schedule.end_time.clone())]
    } else {
        let weekday = day.weekday().num_days_from_sunday() as i32;
        schedule
            .day_windows
            .iter()
            .filter(|window| window.day == weekday && window.enabled)
            .flat_map(|window| {
                window
                    .effective_intervals()
                    .into_iter()
                    .map(|interval| (interval.start_time, interval.end_time))
            })
            .collect()
    };
    for (start, end) in windows {
        if let Some(start_time) = parse_hhmm(&start) {
            if let Some(stamp) = local_datetime(day, start_time) {
                out.push(stamp);
            }
        }
        if let Some(end_time) = parse_hhmm(&end) {
            let end_day = if start > end {
                day + Duration::days(1)
            } else {
                day
            };
            if let Some(stamp) = local_datetime(end_day, end_time) {
                out.push(stamp + Duration::minutes(1));
            }
        }
    }
    out
}

fn parse_hhmm(raw: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(raw, "%H:%M").ok()
}

fn local_datetime(day: chrono::NaiveDate, time: NaiveTime) -> Option<DateTime<Local>> {
    Local
        .from_local_datetime(&day.and_time(time))
        .single()
        .or_else(|| Local.from_local_datetime(&day.and_time(time)).earliest())
}

fn scheduled_layout_at(inputs: &WindowInputs, at: DateTime<Local>) -> Option<String> {
    let day = at.weekday().num_days_from_sunday() as i32;
    let current_time = format!("{:02}:{:02}", at.hour(), at.minute());
    let mut chosen = None;
    let mut ordered = inputs.schedules.clone();
    ordered.sort_by(|left, right| {
        left.start_time
            .cmp(&right.start_time)
            .then_with(|| left.id.cmp(&right.id))
    });
    for schedule in ordered {
        if !crate::schedule::schedule_targets_client_display(
            &schedule,
            &inputs.client_id,
            inputs.display_index,
        ) {
            continue;
        }
        if !schedule.is_active_at(&current_time, day) {
            continue;
        }
        if let Some(layout_id) = resolve_schedule_layout(inputs, &schedule, at) {
            chosen = Some(layout_id);
        }
    }
    chosen
}

fn resolve_schedule_layout(
    inputs: &WindowInputs,
    schedule: &ScheduleEntry,
    at: DateTime<Local>,
) -> Option<String> {
    let now_utc = at.with_timezone(&Utc);
    if !schedule.layout_id.is_empty() {
        return layout_active(inputs, &schedule.layout_id, now_utc)
            .then(|| schedule.layout_id.clone());
    }
    let set_id = schedule
        .layout_set_id
        .as_deref()
        .filter(|id| !id.is_empty())?;
    let set = inputs.sets_by_id.get(set_id)?;
    first_active_set_layout(inputs, set, now_utc)
}

fn resolve_active_layouts(
    inputs: &WindowInputs,
    at: DateTime<Local>,
    assigned: Option<&str>,
    scheduled: Option<&str>,
) -> Vec<String> {
    let now_utc = at.with_timezone(&Utc);
    let candidates = [
        assigned.map(str::to_string),
        scheduled.map(str::to_string),
        inputs.default_layout.clone(),
    ];
    let Some(layout_id) = crate::content_expiry::first_active_layout_id(&candidates, |id| {
        layout_active(inputs, id, now_utc)
    }) else {
        return Vec::new();
    };
    let mut ids = vec![layout_id.clone()];
    if let Some(set) = inputs.sets_by_layout.get(&layout_id) {
        ids.extend(active_set_layouts(inputs, set, now_utc));
    }
    if let Some(scheduled_id) = scheduled {
        if let Some(set) = inputs.sets_by_layout.get(scheduled_id) {
            ids.extend(active_set_layouts(inputs, set, now_utc));
        }
        if let Some(schedule) = active_set_schedule(inputs, at) {
            if let Some(set_id) = schedule.layout_set_id.as_deref() {
                if let Some(set) = inputs.sets_by_id.get(set_id) {
                    ids.extend(active_set_layouts(inputs, set, now_utc));
                }
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids.retain(|id| layout_active(inputs, id, now_utc));
    ids
}

fn active_set_schedule(inputs: &WindowInputs, at: DateTime<Local>) -> Option<&ScheduleEntry> {
    let day = at.weekday().num_days_from_sunday() as i32;
    let current_time = format!("{:02}:{:02}", at.hour(), at.minute());
    let mut chosen = None;
    let mut ordered: Vec<&ScheduleEntry> = inputs.schedules.iter().collect();
    ordered.sort_by(|left, right| {
        left.start_time
            .cmp(&right.start_time)
            .then_with(|| left.id.cmp(&right.id))
    });
    for schedule in ordered {
        if crate::schedule::schedule_targets_client_display(
            schedule,
            &inputs.client_id,
            inputs.display_index,
        ) && schedule.is_active_at(&current_time, day)
            && schedule
                .layout_set_id
                .as_deref()
                .is_some_and(|id| !id.is_empty())
        {
            chosen = Some(schedule);
        }
    }
    chosen
}

fn layout_active(inputs: &WindowInputs, id: &str, now: DateTime<Utc>) -> bool {
    inputs
        .layouts
        .get(id)
        .is_some_and(|layout| crate::content_expiry::layout_is_active(layout, now))
}

fn active_set_layouts(
    inputs: &WindowInputs,
    set: &LayoutSetWithItems,
    now: DateTime<Utc>,
) -> Vec<String> {
    set.items
        .iter()
        .filter(|entry| {
            crate::content_expiry::entry_window_is_active(entry, now)
                && layout_active(inputs, &entry.layout_id, now)
        })
        .map(|entry| entry.layout_id.clone())
        .collect()
}

fn first_active_set_layout(
    inputs: &WindowInputs,
    set: &LayoutSetWithItems,
    now: DateTime<Utc>,
) -> Option<String> {
    active_set_layouts(inputs, set, now).into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{LayoutSetEntry, Widget, WidgetType};
    use crate::schedule::DAY_EVERY;

    fn layout(id: &str, url: Option<&str>) -> Layout {
        Layout {
            id: id.to_string(),
            name: id.to_string(),
            widgets: url
                .map(|url| {
                    vec![Widget {
                        id: format!("{id}-img"),
                        widget_type: WidgetType::Image,
                        x: 0.0,
                        y: 0.0,
                        w: 10.0,
                        h: 10.0,
                        z: 1,
                        props: serde_json::json!({ "url": url }),
                    }]
                })
                .unwrap_or_default(),
            interactive: false,
            canvas_orientation: "landscape".to_string(),
            folder_id: None,
            page_type: "single".to_string(),
            timing_mode: "global".to_string(),
            duration: 15,
            shuffle: false,
            items: vec![],
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            data_capture: None,
            interactive_theme: None,
            kind: "signage".to_string(),
            publish_at: None,
            expires_at: None,
        }
    }

    fn schedule(id: &str, layout_id: &str, start: &str, end: &str) -> ScheduleEntry {
        ScheduleEntry {
            id: id.to_string(),
            display: "client-a:0".to_string(),
            layout_id: layout_id.to_string(),
            layout_set_id: None,
            day_of_week: DAY_EVERY,
            day_windows: vec![],
            start_time: start.to_string(),
            end_time: end.to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            action: "switch_layout".to_string(),
            target_client: Some("client-a".to_string()),
            power_state: None,
            display_name: None,
            control_method: None,
            display_index: Some(0),
            brightness: None,
            contrast: None,
            end_action: "none".to_string(),
        }
    }

    fn local_at(hour: u32, minute: u32) -> DateTime<Local> {
        let date = Local::now().date_naive();
        local_datetime(date, NaiveTime::from_hms_opt(hour, minute, 0).unwrap()).unwrap()
    }

    fn inputs(
        now: DateTime<Local>,
        assigned: Option<&str>,
        default_layout: Option<&str>,
        schedules: Vec<ScheduleEntry>,
        layouts: Vec<Layout>,
    ) -> WindowInputs {
        WindowInputs {
            now,
            lookahead: Duration::hours(24),
            assigned: assigned.map(str::to_string),
            default_layout: default_layout.map(str::to_string),
            schedules,
            layouts: layouts
                .into_iter()
                .map(|layout| (layout.id.clone(), layout))
                .collect(),
            sets_by_layout: HashMap::new(),
            sets_by_id: HashMap::new(),
            client_id: "client-a".to_string(),
            display_index: 0,
        }
    }

    fn ids(needs: &[LayoutNeed]) -> Vec<String> {
        needs.iter().map(|need| need.layout_id.clone()).collect()
    }

    #[test]
    fn parse_sha256_rejects_path_traversal_and_short_values() {
        assert!(parse_sha256(&"a".repeat(64)).is_some());
        assert!(parse_sha256("../etc/passwd").is_none());
        assert!(parse_sha256("abcd").is_none());
        assert!(parse_sha256(&format!("{}/../{}", "a".repeat(32), "b".repeat(32))).is_none());
        assert!(!is_by_hash_path("/media/by-hash/../secret"));
        assert!(is_by_hash_path(&format!(
            "/media/by-hash/{}",
            "b".repeat(64)
        )));
    }

    #[test]
    fn parse_byte_range_supports_prefix_suffix_and_open_end() {
        let range = parse_byte_range(Some("bytes=0-3"), 10).unwrap().unwrap();
        assert_eq!(range.start, 0);
        assert_eq!(range.end_inclusive, Some(3));
        let open = parse_byte_range(Some("bytes=4-"), 10).unwrap().unwrap();
        assert_eq!(open.start, 4);
        assert_eq!(open.end_inclusive, Some(9));
        let suffix = parse_byte_range(Some("bytes=-2"), 10).unwrap().unwrap();
        assert_eq!(suffix.start, 8);
        assert_eq!(
            parse_byte_range(Some("bytes=50-60"), 10),
            Err(RangeError::Unsatisfiable)
        );
    }

    #[test]
    fn settings_clamp_lookahead_and_default_caps() {
        let settings = PrefetchSettings {
            lookahead_hours: 100,
            quiet_start: Some("22:00".into()),
            quiet_end: Some("06:00".into()),
            quiet_mbps: 0.0,
            normal_mbps: -1.0,
        }
        .normalize();
        assert_eq!(settings.lookahead_hours, MAX_LOOKAHEAD_HOURS);
        assert_eq!(settings.quiet_mbps, DEFAULT_QUIET_MBPS);
        assert_eq!(settings.normal_mbps, DEFAULT_NORMAL_MBPS);
        assert_eq!(PrefetchSettings::default().lookahead_hours, 24);
    }

    #[test]
    fn window_includes_current_layout_and_upcoming_schedule_boundary() {
        let now = local_at(9, 0);
        let needs = layouts_needed_in_window(&inputs(
            now,
            Some("layout-now"),
            Some("layout-default"),
            vec![schedule("s-later", "layout-later", "10:00", "12:00")],
            vec![
                layout("layout-now", Some("/uploads/images/now.png")),
                layout("layout-later", Some("/uploads/images/later.png")),
                layout("layout-default", Some("/uploads/images/default.png")),
            ],
        ));
        let found = ids(&needs);
        assert!(found.contains(&"layout-now".to_string()));
        assert!(found.contains(&"layout-later".to_string()));
        let later = needs
            .iter()
            .find(|need| need.layout_id == "layout-later")
            .unwrap();
        assert!(later.needed_by > now.with_timezone(&Utc));
    }

    #[test]
    fn overlapping_schedules_keep_the_later_winner() {
        let now = local_at(9, 30);
        let needs = layouts_needed_in_window(&inputs(
            now,
            Some("layout-a"),
            Some("layout-default"),
            vec![
                schedule("s-a", "layout-a", "09:00", "11:00"),
                schedule("s-b", "layout-b", "09:15", "10:00"),
            ],
            vec![
                layout("layout-a", None),
                layout("layout-b", None),
                layout("layout-default", None),
            ],
        ));
        let found = ids(&needs);
        assert!(found.contains(&"layout-a".to_string()));
        assert!(found.contains(&"layout-b".to_string()));
    }

    #[test]
    fn default_layout_is_used_when_nothing_is_assigned() {
        let now = local_at(8, 0);
        let needs = layouts_needed_in_window(&inputs(
            now,
            None,
            Some("layout-default"),
            vec![],
            vec![layout("layout-default", None)],
        ));
        assert_eq!(ids(&needs), vec!["layout-default".to_string()]);
    }

    #[test]
    fn expired_assigned_layout_falls_back_to_default() {
        let now = local_at(8, 0);
        let mut expired = layout("layout-expired", None);
        expired.expires_at = Some((now.with_timezone(&Utc) - Duration::hours(1)).to_rfc3339());
        let needs = layouts_needed_in_window(&inputs(
            now,
            Some("layout-expired"),
            Some("layout-default"),
            vec![],
            vec![expired, layout("layout-default", None)],
        ));
        assert_eq!(ids(&needs), vec!["layout-default".to_string()]);
    }

    #[test]
    fn expiry_inside_the_window_falls_back_after_the_boundary() {
        let now = local_at(8, 0);
        let mut current = layout("layout-current", None);
        current.expires_at = Some((now.with_timezone(&Utc) + Duration::hours(2)).to_rfc3339());
        let needs = layouts_needed_in_window(&inputs(
            now,
            Some("layout-current"),
            Some("layout-default"),
            vec![],
            vec![current, layout("layout-default", None)],
        ));
        let found = ids(&needs);
        assert!(found.contains(&"layout-current".to_string()));
        assert!(found.contains(&"layout-default".to_string()));
    }

    #[test]
    fn layout_set_members_are_included_for_scheduled_sets() {
        let now = local_at(9, 0);
        let mut window = inputs(
            now,
            Some("layout-default"),
            Some("layout-default"),
            vec![{
                let mut entry = schedule("s-set", "", "10:00", "12:00");
                entry.layout_set_id = Some("set-1".to_string());
                entry
            }],
            vec![
                layout("layout-default", None),
                layout("set-a", None),
                layout("set-b", None),
            ],
        );
        window.sets_by_id.insert(
            "set-1".to_string(),
            LayoutSetWithItems {
                id: "set-1".to_string(),
                name: "Set".to_string(),
                shuffle: false,
                dwell_secs: 15,
                items: vec![
                    LayoutSetEntry {
                        id: "e1".to_string(),
                        layout_set_id: "set-1".to_string(),
                        layout_id: "set-a".to_string(),
                        position: 0,
                        interval_secs: Some(15),
                        transition: None,
                        publish_at: None,
                        expires_at: None,
                    },
                    LayoutSetEntry {
                        id: "e2".to_string(),
                        layout_set_id: "set-1".to_string(),
                        layout_id: "set-b".to_string(),
                        position: 1,
                        interval_secs: Some(15),
                        transition: None,
                        publish_at: None,
                        expires_at: None,
                    },
                ],
                created_at: "2026-01-01T00:00:00Z".to_string(),
                updated_at: "2026-01-01T00:00:00Z".to_string(),
            },
        );
        let found = ids(&layouts_needed_in_window(&window));
        assert!(found.contains(&"set-a".to_string()));
        assert!(found.contains(&"set-b".to_string()));
    }

    #[test]
    fn dedupe_keeps_the_earliest_needed_by_for_the_same_hash() {
        let assets = dedupe_assets(vec![
            PrefetchAsset {
                sha256: "aa".repeat(32),
                url: by_hash_url(&"aa".repeat(32)),
                size: 10,
                needed_by: "2026-12-27T12:00:00Z".to_string(),
                mime: "image/png".to_string(),
                path: Some("/uploads/images/a.png".to_string()),
                paths: vec!["/uploads/images/a.png".to_string()],
            },
            PrefetchAsset {
                sha256: "aa".repeat(32),
                url: by_hash_url(&"aa".repeat(32)),
                size: 10,
                needed_by: "2026-12-27T10:00:00Z".to_string(),
                mime: "image/png".to_string(),
                path: Some("/uploads/images/alias.png".to_string()),
                paths: vec!["/uploads/images/alias.png".to_string()],
            },
            PrefetchAsset {
                sha256: "bb".repeat(32),
                url: by_hash_url(&"bb".repeat(32)),
                size: 20,
                needed_by: "2026-12-27T11:00:00Z".to_string(),
                mime: "video/mp4".to_string(),
                path: Some("/uploads/videos/b.mp4".to_string()),
                paths: vec!["/uploads/videos/b.mp4".to_string()],
            },
        ]);
        assert_eq!(assets.len(), 2);
        assert_eq!(assets[0].needed_by, "2026-12-27T10:00:00Z");
        assert_eq!(assets[0].sha256, "aa".repeat(32));
        assert!(assets[0]
            .paths
            .contains(&"/uploads/images/a.png".to_string()));
        assert!(assets[0]
            .paths
            .contains(&"/uploads/images/alias.png".to_string()));
    }

    #[test]
    fn parse_client_status_accepts_staging_counts_and_rejects_garbage() {
        let parsed = parse_client_status(&serde_json::json!({
            "ready": 3,
            "total": 5,
            "bytes_ready": 30,
            "bytes_total": 50,
            "last_error": null,
            "cache_bytes": 30,
            "quota_bytes": 2147483648u64
        }))
        .unwrap();
        assert_eq!(parsed.ready, 3);
        assert_eq!(staged_status_label(Some(&parsed), 5), "3 of 5 staged");
        assert!(parse_client_status(&serde_json::json!({"ready": "nope"})).is_none());
        assert_eq!(staged_status_label(None, 5), "not reported yet");
        let manifest = PrefetchManifest {
            prefetch_assets: Vec::new(),
            prefetch_manifest_version: "v".to_string(),
            prefetch_lookahead_hours: 24,
            prefetch_quiet_window: PrefetchQuietWindow {
                start: None,
                end: None,
                quiet_mbps: 8.0,
                normal_mbps: 2.0,
            },
        };
        assert_eq!(summarize_manifest(0, &manifest).staged_status, "not reported yet");
    }
}
