//! Client update rings, stored signed releases, and staged rollouts.
//!
//! Existing players still fetch `/install/player-client.sh`. When a request
//! carries a valid client token, that path serves the release targeted for the
//! client's ring. Fresh installs without a token keep receiving the current
//! default artifact. With no rollouts configured, update-check matches the
//! previous single-artifact behaviour.

use axum::{
    extract::{DefaultBodyLimit, Multipart, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{Duration, Utc};
use ring::signature::{UnparsedPublicKey, ED25519};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path as StdPath, PathBuf};
use uuid::Uuid;

use crate::api::{validate_client_identifier, ClientRepository};
use crate::postgres::{ClientReleaseRow, ClientRolloutRow};

pub const MAX_INSTALLER_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SIGNATURE_BYTES: usize = 16 * 1024;
pub const DEFAULT_BAKE_HOURS: i64 = 24;
pub const JOB_CLIENT_ROLLOUT: &str = crate::advisory_lock::JOB_CLIENT_ROLLOUT;
const BATCH_STEPS: &[i32] = &[10, 25, 50, 100];
const ACTIVE_STATES: &[&str] = &["canary", "baking", "rolling", "paused"];

#[derive(Debug, Clone)]
pub struct TargetedRelease {
    pub version: String,
    pub release_tag: String,
    pub sha256: String,
    pub artifact_url: String,
    pub signature_url: String,
    pub release_id: Option<String>,
    pub artifact_bytes: Vec<u8>,
    pub signature_bytes: Option<Vec<u8>>,
}

fn releases_root() -> PathBuf {
    crate::storage::signage_data_dir().join("client-releases")
}

fn safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn bake_hours() -> i64 {
    std::env::var("SIGNAGE_CLIENT_UPDATE_BAKE_HOURS")
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(DEFAULT_BAKE_HOURS)
        .clamp(1, 24 * 14)
}

fn public_key_path() -> PathBuf {
    if let Ok(path) = std::env::var("SIGNAGE_CLIENT_UPDATE_PUBLIC_KEY") {
        if !path.trim().is_empty() {
            return PathBuf::from(path);
        }
    }
    crate::version::static_dir_path().join("install/screentra-cast-client-update.pub")
}

fn pem_raw_ed25519_public_key(pem: &str) -> Result<Vec<u8>, String> {
    const SPKI_PREFIX: [u8; 12] = [
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    let begin = "-----BEGIN PUBLIC KEY-----";
    let end = "-----END PUBLIC KEY-----";
    let start = pem
        .find(begin)
        .ok_or_else(|| "client-update public key is not PEM".to_string())?
        + begin.len();
    let stop = pem
        .find(end)
        .ok_or_else(|| "client-update public key is not PEM".to_string())?;
    if stop < start {
        return Err("client-update public key is not PEM".to_string());
    }
    let body: String = pem[start..stop]
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    let der = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, body)
        .map_err(|_| "client-update public key is not valid base64".to_string())?;
    if der.len() != SPKI_PREFIX.len() + 32 || der[..SPKI_PREFIX.len()] != SPKI_PREFIX {
        return Err("client-update public key is not Ed25519".to_string());
    }
    Ok(der[SPKI_PREFIX.len()..].to_vec())
}

pub fn verify_installer_signature(installer: &[u8], signature: &[u8]) -> Result<(), String> {
    if signature.len() != 64 {
        return Err("client release signature must be 64 bytes".to_string());
    }
    let pem = fs::read_to_string(public_key_path())
        .map_err(|_| "pinned client-update public key is unavailable".to_string())?;
    let public = pem_raw_ed25519_public_key(&pem)?;
    UnparsedPublicKey::new(&ED25519, public)
        .verify(installer, signature)
        .map_err(|_| "client release signature verification failed".to_string())
}

pub fn extract_installer_version(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    for line in text.lines().take(400) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("VERSION=\"${RIPLEY_CLIENT_VERSION:-") {
            let version = rest.trim_end_matches("}\"").trim_end_matches('"');
            if valid_release_token(version) {
                return Some(version.to_string());
            }
        }
        if let Some(rest) = trimmed.strip_prefix("VERSION=") {
            let version = rest.trim_matches('"');
            if valid_release_token(version) {
                return Some(version.to_string());
            }
        }
    }
    None
}

fn valid_release_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value != "__SCREENTRA_RELEASE_VERSION__"
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
}

fn valid_ring(value: &str) -> bool {
    matches!(value, "canary" | "stable" | "pinned")
}

/// Deterministic 0-99 bucket for stable-ring batch targeting.
pub fn client_batch_bucket(client_id: &str) -> u8 {
    let digest = Sha256::digest(client_id.as_bytes());
    let value = u64::from_be_bytes(digest[..8].try_into().unwrap_or([0; 8]));
    (value % 100) as u8
}

fn client_in_batch(client_id: &str, batch_percent: i32) -> bool {
    if batch_percent >= 100 {
        return true;
    }
    if batch_percent <= 0 {
        return false;
    }
    i32::from(client_batch_bucket(client_id)) < batch_percent
}

fn matches_filter(value: Option<&str>, filter: Option<&str>) -> bool {
    match filter.map(str::trim).filter(|item| !item.is_empty()) {
        None => true,
        Some(expected) => value.map(str::trim) == Some(expected),
    }
}

fn versions_match(client_version: Option<&str>, release: &ClientReleaseRow) -> bool {
    let Some(client) = client_version.map(str::trim).filter(|value| !value.is_empty()) else {
        return false;
    };
    let client = client.trim_start_matches('v');
    let version = release.version.trim_start_matches('v');
    let tag = release.release_tag.trim_start_matches('v');
    client == version || client == tag
}

fn write_release_file(path: &StdPath, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("create release dir: {error}"))?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut file = File::create(&tmp).map_err(|error| format!("write release: {error}"))?;
        file.write_all(bytes)
            .map_err(|error| format!("write release: {error}"))?;
        file.sync_all()
            .map_err(|error| format!("sync release: {error}"))?;
    }
    fs::rename(&tmp, path).map_err(|error| format!("store release: {error}"))?;
    Ok(())
}

fn read_release_bytes(path: &str, limit: usize) -> Result<Vec<u8>, String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| format!("stat release: {error}"))?;
    if !metadata.is_file() {
        return Err("release artifact is not a regular file".to_string());
    }
    if metadata.len() as usize > limit {
        return Err("release artifact exceeds its size limit".to_string());
    }
    fs::read(path).map_err(|error| format!("read release: {error}"))
}

fn static_installer_paths() -> (PathBuf, PathBuf) {
    let dir = crate::version::static_dir_path().join("install");
    (dir.join("player-client.sh"), dir.join("player-client.sh.sig"))
}

fn read_static_legacy() -> Result<(Vec<u8>, Option<Vec<u8>>), (StatusCode, String)> {
    let (installer, signature) = static_installer_paths();
    let bytes = fs::read(&installer).map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "client update artifact is unavailable".to_string(),
        )
    })?;
    if bytes.len() > MAX_INSTALLER_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "client update artifact is too large".to_string(),
        ));
    }
    let sig = fs::read(&signature).ok();
    Ok((bytes, sig))
}

fn targeted_from_release(release: &ClientReleaseRow) -> Result<TargetedRelease, String> {
    let artifact_bytes = read_release_bytes(&release.artifact_path, MAX_INSTALLER_BYTES)?;
    let signature_bytes = read_release_bytes(&release.signature_path, MAX_SIGNATURE_BYTES).ok();
    Ok(TargetedRelease {
        version: release.version.clone(),
        release_tag: release.release_tag.clone(),
        sha256: release.sha256.clone(),
        artifact_url: "/install/player-client.sh".to_string(),
        signature_url: "/install/player-client.sh.sig".to_string(),
        release_id: Some(release.id.clone()),
        artifact_bytes,
        signature_bytes,
    })
}

fn targeted_from_legacy() -> Result<TargetedRelease, (StatusCode, String)> {
    let (bytes, sig) = read_static_legacy()?;
    let digest = sha256_hex(&bytes);
    Ok(TargetedRelease {
        version: crate::version::VERSION.to_string(),
        release_tag: crate::version::release_tag().to_string(),
        sha256: digest,
        artifact_url: "/install/player-client.sh".to_string(),
        signature_url: "/install/player-client.sh.sig".to_string(),
        release_id: None,
        artifact_bytes: bytes,
        signature_bytes: sig,
    })
}

async fn current_default_release(
    repository: &ClientRepository,
) -> Result<Option<ClientReleaseRow>, String> {
    if let Some(completed) = repository.get_latest_completed_client_rollout().await? {
        if let Some(release) = repository.get_client_release(&completed.release_id).await? {
            return Ok(Some(release));
        }
    }
    if let Ok((bytes, _)) = read_static_legacy() {
        let digest = sha256_hex(&bytes);
        if let Some(seeded) = repository.get_client_release_by_sha256(&digest).await? {
            return Ok(Some(seeded));
        }
    }
    Ok(None)
}

fn rollout_is_active(state: &str) -> bool {
    ACTIVE_STATES.contains(&state)
}

async fn resolve_target_for_client(
    repository: &ClientRepository,
    client_id: &str,
) -> Result<TargetedRelease, (StatusCode, String)> {
    let ring = repository
        .get_client_update_ring(client_id)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?
        .unwrap_or_else(|| "stable".to_string());
    if ring == "pinned" {
        return current_or_legacy(repository).await;
    }
    let active = repository.get_active_client_rollout().await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    if let Some(rollout) = active {
        if let Some(release) = repository
            .get_client_release(&rollout.release_id)
            .await
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal server error".to_string(),
                )
            })?
        {
            if client_should_receive_rollout(repository, client_id, &ring, &rollout).await? {
                return targeted_from_release(&release).map_err(|_| {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        "client update artifact is unavailable".to_string(),
                    )
                });
            }
        }
    }
    current_or_legacy(repository).await
}

async fn current_or_legacy(
    repository: &ClientRepository,
) -> Result<TargetedRelease, (StatusCode, String)> {
    match current_default_release(repository).await {
        Ok(Some(release)) => match targeted_from_release(&release) {
            Ok(targeted) => Ok(targeted),
            Err(_) => targeted_from_legacy(),
        },
        _ => targeted_from_legacy(),
    }
}

async fn client_should_receive_rollout(
    repository: &ClientRepository,
    client_id: &str,
    ring: &str,
    rollout: &ClientRolloutRow,
) -> Result<bool, (StatusCode, String)> {
    if ring == "pinned" {
        return Ok(false);
    }
    if rollout.state == "paused" {
        // Paused rollouts stop offering the release to clients that have not
        // updated yet. Resume restores the previous targeting rules.
        return Ok(false);
    }
    let tags = repository
        .get_client_site_tags(client_id)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?
        .unwrap_or((None, None));
    if !matches_filter(tags.0.as_deref(), rollout.site_filter.as_deref())
        || !matches_filter(tags.1.as_deref(), rollout.building_filter.as_deref())
    {
        return Ok(false);
    }
    match rollout.state.as_str() {
        "canary" | "baking" => Ok(ring == "canary"),
        "rolling" => {
            if ring == "canary" {
                Ok(true)
            } else if ring == "stable" {
                Ok(client_in_batch(client_id, rollout.batch_percent))
            } else {
                Ok(false)
            }
        }
        "paused" => Ok(false),
        _ => Ok(false),
    }
}

pub async fn seed_served_client_release(repository: &ClientRepository) -> Result<(), String> {
    let (installer_path, signature_path) = static_installer_paths();
    if !installer_path.is_file() {
        return Ok(());
    }
    let bytes = fs::read(&installer_path).map_err(|error| format!("read served installer: {error}"))?;
    if bytes.is_empty() || bytes.len() > MAX_INSTALLER_BYTES {
        return Ok(());
    }
    let digest = sha256_hex(&bytes);
    if repository.get_client_release_by_sha256(&digest).await?.is_some() {
        return Ok(());
    }
    let signature = fs::read(&signature_path).unwrap_or_default();
    if signature.len() == 64 {
        if let Err(error) = verify_installer_signature(&bytes, &signature) {
            log::warn!("served client installer signature was not imported: {error}");
        }
    }
    let id = format!("seed-{}", &digest[..16]);
    let dir = releases_root().join(&id);
    let artifact_path = dir.join("player-client.sh");
    let sig_path = dir.join("player-client.sh.sig");
    write_release_file(&artifact_path, &bytes)?;
    if !signature.is_empty() {
        write_release_file(&sig_path, &signature)?;
    } else {
        write_release_file(&sig_path, b"")?;
    }
    let version = extract_installer_version(&bytes).unwrap_or_else(|| crate::version::VERSION.to_string());
    let row = ClientReleaseRow {
        id,
        version: version.clone(),
        release_tag: if crate::version::release_tag().trim_start_matches('v') == version {
            crate::version::release_tag().to_string()
        } else {
            format!("v{version}")
        },
        sha256: digest,
        artifact_path: artifact_path.to_string_lossy().to_string(),
        signature_path: sig_path.to_string_lossy().to_string(),
        uploaded_at: Utc::now().to_rfc3339(),
        uploaded_by: Some("startup-seed".to_string()),
        notes: Some("Imported from the served static installer".to_string()),
    };
    repository.insert_client_release(&row).await?;
    log::info!("seeded served client release {}", row.sha256);
    Ok(())
}

pub async fn update_check_payload(
    repository: &ClientRepository,
    client_id: &str,
    current_sha256: &str,
    client_version: Option<&str>,
) -> Result<serde_json::Value, (StatusCode, String)> {
    let ring = repository
        .get_client_update_ring(client_id)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?
        .unwrap_or_else(|| "stable".to_string());
    let target = resolve_target_for_client(repository, client_id).await?;
    let update_required = if ring == "pinned" {
        false
    } else {
        crate::api::client_update_required(
            current_sha256,
            &target.sha256,
            client_version,
            &target.release_tag,
        )
    };
    let mut payload = serde_json::json!({
        "client_id": client_id,
        "update_required": update_required,
        "version": target.version,
        "release_tag": target.release_tag,
        "sha256": target.sha256,
        "artifact_url": target.artifact_url,
        "signature_url": target.signature_url,
    });
    if let Some(object) = payload.as_object_mut() {
        object.insert("update_ring".to_string(), serde_json::json!(ring));
        if let Some(release_id) = target.release_id {
            object.insert("release_id".to_string(), serde_json::json!(release_id));
            object.insert(
                "release_artifact_url".to_string(),
                serde_json::json!(format!("/install/releases/{release_id}/player-client.sh")),
            );
            object.insert(
                "release_signature_url".to_string(),
                serde_json::json!(format!("/install/releases/{release_id}/player-client.sh.sig")),
            );
        }
    }
    Ok(payload)
}

fn file_response(bytes: Vec<u8>, content_type: &'static str) -> Response {
    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

async fn client_id_from_token(
    repository: &ClientRepository,
    headers: &HeaderMap,
) -> Option<String> {
    let supplied = headers
        .get("X-SCREENTRA-CLIENT-TOKEN")
        .and_then(|value| value.to_str().ok())
        .filter(|value| (32..=256).contains(&value.len()) && value.is_ascii())?;
    let hash = crate::heartbeat_buffer::hash_client_auth_token(supplied);
    repository
        .find_client_id_by_auth_token_hash(&hash)
        .await
        .ok()
        .flatten()
}

async fn serve_legacy_artifact(
    repository: ClientRepository,
    headers: HeaderMap,
    signature: bool,
) -> Result<Response, (StatusCode, String)> {
    let targeted = if let Some(client_id) = client_id_from_token(&repository, &headers).await {
        resolve_target_for_client(&repository, &client_id).await?
    } else {
        current_or_legacy(&repository).await?
    };
    if signature {
        let bytes = targeted.signature_bytes.ok_or((
            StatusCode::SERVICE_UNAVAILABLE,
            "client update signature is unavailable".to_string(),
        ))?;
        Ok(file_response(bytes, "application/octet-stream"))
    } else {
        Ok(file_response(targeted.artifact_bytes, "text/x-shellscript"))
    }
}

pub async fn serve_player_client(
    State(repository): State<ClientRepository>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    serve_legacy_artifact(repository, headers, false).await
}

pub async fn serve_player_client_sig(
    State(repository): State<ClientRepository>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    serve_legacy_artifact(repository, headers, true).await
}

async fn serve_release_file(
    repository: ClientRepository,
    release_id: String,
    signature: bool,
) -> Result<Response, (StatusCode, String)> {
    if !safe_id(&release_id) {
        return Err((StatusCode::BAD_REQUEST, "invalid release identifier".to_string()));
    }
    let release = repository
        .get_client_release(&release_id)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?
        .ok_or((StatusCode::NOT_FOUND, "client release not found".to_string()))?;
    let path = if signature {
        &release.signature_path
    } else {
        &release.artifact_path
    };
    let limit = if signature {
        MAX_SIGNATURE_BYTES
    } else {
        MAX_INSTALLER_BYTES
    };
    let bytes = read_release_bytes(path, limit).map_err(|_| {
        (
            StatusCode::NOT_FOUND,
            "client release artifact not found".to_string(),
        )
    })?;
    Ok(file_response(
        bytes,
        if signature {
            "application/octet-stream"
        } else {
            "text/x-shellscript"
        },
    ))
}

pub async fn serve_release_artifact(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<Response, (StatusCode, String)> {
    serve_release_file(repository, id, false).await
}

pub async fn serve_release_signature(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<Response, (StatusCode, String)> {
    serve_release_file(repository, id, true).await
}

fn require_manage_clients(
    principal: &crate::middleware::AuthenticatedPrincipal,
) -> Result<(), (StatusCode, String)> {
    if crate::middleware::role_has_capability(&principal.role, "manage_clients") {
        Ok(())
    } else {
        Err((StatusCode::FORBIDDEN, "manage_clients required".to_string()))
    }
}

fn require_writable() -> Result<(), (StatusCode, String)> {
    if crate::maintenance::is_read_only() {
        Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "maintenance_read_only".to_string(),
        ))
    } else {
        Ok(())
    }
}

async fn audit(
    repository: &ClientRepository,
    principal: &crate::middleware::AuthenticatedPrincipal,
    event_type: &str,
    target: &str,
    detail: &str,
) {
    let now = Utc::now().to_rfc3339();
    let _ = repository
        .record_audit_event(
            Some(&principal.username),
            Some(&principal.role),
            event_type,
            Some(target),
            "success",
            Some(detail),
            &now,
        )
        .await;
}

fn release_json(row: &ClientReleaseRow) -> serde_json::Value {
    serde_json::json!({
        "id": row.id,
        "version": row.version,
        "release_tag": row.release_tag,
        "sha256": row.sha256,
        "uploaded_at": row.uploaded_at,
        "uploaded_by": row.uploaded_by,
        "notes": row.notes,
        "artifact_url": format!("/install/releases/{}/player-client.sh", row.id),
        "signature_url": format!("/install/releases/{}/player-client.sh.sig", row.id),
    })
}

async fn rollout_progress(
    repository: &ClientRepository,
    rollout: &ClientRolloutRow,
    release: Option<&ClientReleaseRow>,
) -> Result<serde_json::Value, String> {
    let clients = repository.list_client_update_targets().await?;
    let mut rings = serde_json::Map::new();
    for ring_name in ["canary", "stable", "pinned"] {
        rings.insert(
            ring_name.to_string(),
            serde_json::json!({"updated": 0, "pending": 0, "unhealthy": 0, "rolled_back": 0, "total": 0}),
        );
    }
    for client in clients {
        if client.is_virtual || !client.enrolled {
            continue;
        }
        if !matches_filter(client.site.as_deref(), rollout.site_filter.as_deref())
            || !matches_filter(client.building.as_deref(), rollout.building_filter.as_deref())
        {
            continue;
        }
        let targeted = match client.update_ring.as_str() {
            "canary" => matches!(rollout.state.as_str(), "canary" | "baking" | "rolling" | "paused"),
            "stable" => {
                rollout.state == "completed"
                    || ((rollout.state == "rolling" || rollout.state == "paused")
                        && client_in_batch(&client.id, rollout.batch_percent))
            }
            _ => false,
        };
        if !targeted && client.update_ring != "pinned" {
            continue;
        }
        let displays = repository
            .list_client_displays(&client.id)
            .await
            .map(|(_, _, rows)| rows)
            .unwrap_or_default();
        let unhealthy = displays.iter().any(|display| {
            matches!(display.health.as_deref(), Some("blank") | Some("frozen"))
        });
        let updated = release
            .map(|release| versions_match(client.version.as_deref(), release))
            .unwrap_or(false);
        let rolled_back = client_rolled_back(client.last_update_result.as_deref());
        if let Some(entry) = rings.get_mut(&client.update_ring) {
            let updated_count = entry["updated"].as_i64().unwrap_or(0) + i64::from(updated);
            let pending_count = entry["pending"].as_i64().unwrap_or(0) + i64::from(!updated);
            let unhealthy_count = entry["unhealthy"].as_i64().unwrap_or(0) + i64::from(unhealthy);
            let rolled_back_count = entry["rolled_back"].as_i64().unwrap_or(0) + i64::from(rolled_back);
            let total = entry["total"].as_i64().unwrap_or(0) + 1;
            *entry = serde_json::json!({
                "updated": updated_count,
                "pending": pending_count,
                "unhealthy": unhealthy_count,
                "rolled_back": rolled_back_count,
                "total": total,
            });
        }
    }
    Ok(serde_json::Value::Object(rings))
}

async fn rollout_json(
    repository: &ClientRepository,
    row: &ClientRolloutRow,
) -> Result<serde_json::Value, String> {
    let release = repository.get_client_release(&row.release_id).await?;
    let progress = rollout_progress(repository, row, release.as_ref()).await?;
    let bake_remaining_seconds = row.bake_until.as_deref().and_then(|until| {
        chrono::DateTime::parse_from_rfc3339(until)
            .ok()
            .map(|stamp| (stamp.with_timezone(&Utc) - Utc::now()).num_seconds().max(0))
    });
    Ok(serde_json::json!({
        "id": row.id,
        "release_id": row.release_id,
        "ring": row.ring,
        "state": row.state,
        "started_at": row.started_at,
        "bake_until": row.bake_until,
        "bake_remaining_seconds": bake_remaining_seconds,
        "batch_percent": row.batch_percent,
        "site_filter": row.site_filter,
        "building_filter": row.building_filter,
        "paused_reason": row.paused_reason,
        "created_by": row.created_by,
        "updated_at": row.updated_at,
        "release": release.as_ref().map(release_json),
        "progress": progress,
    }))
}

pub async fn list_releases(
    State(repository): State<ClientRepository>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let rows = repository.list_client_releases().await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    Ok(Json(serde_json::json!({
        "releases": rows.iter().map(release_json).collect::<Vec<_>>(),
    })))
}

async fn read_multipart_release(
    mut multipart: Multipart,
) -> Result<(Vec<u8>, Vec<u8>, Option<String>, Option<String>, Option<String>), (StatusCode, String)>
{
    let mut installer = None;
    let mut signature = None;
    let mut version = None;
    let mut release_tag = None;
    let mut notes = None;
    while let Some(field) = multipart.next_field().await.map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "unable to read client release upload".to_string(),
        )
    })? {
        let name = field.name().unwrap_or("").to_string();
        let limit = match name.as_str() {
            "installer" | "artifact" | "file" => MAX_INSTALLER_BYTES,
            "signature" | "sig" => MAX_SIGNATURE_BYTES,
            _ => 4096,
        };
        let mut bytes = Vec::new();
        let mut field = field;
        while let Some(chunk) = field.chunk().await.map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "unable to read client release upload".to_string(),
            )
        })? {
            if bytes.len().saturating_add(chunk.len()) > limit {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "client release upload exceeds its size limit".to_string(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        match name.as_str() {
            "installer" | "artifact" | "file" => installer = Some(bytes),
            "signature" | "sig" => signature = Some(bytes),
            "version" => version = String::from_utf8(bytes).ok(),
            "release_tag" => release_tag = String::from_utf8(bytes).ok(),
            "notes" => notes = String::from_utf8(bytes).ok(),
            _ => {}
        }
    }
    let installer = installer.filter(|bytes| !bytes.is_empty()).ok_or((
        StatusCode::BAD_REQUEST,
        "installer file is required".to_string(),
    ))?;
    let signature = signature.filter(|bytes| !bytes.is_empty()).ok_or((
        StatusCode::BAD_REQUEST,
        "signature file is required".to_string(),
    ))?;
    Ok((installer, signature, version, release_tag, notes))
}

pub async fn upload_release(
    State(repository): State<ClientRepository>,
    axum::extract::Extension(principal): axum::extract::Extension<crate::middleware::AuthenticatedPrincipal>,
    multipart: Multipart,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, String)> {
    require_manage_clients(&principal)?;
    require_writable()?;
    let (installer, signature, version, release_tag, notes) = read_multipart_release(multipart).await?;
    if installer.len() > MAX_INSTALLER_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "client release installer exceeds 16 MiB".to_string(),
        ));
    }
    let row = store_uploaded_release(
        &repository,
        &installer,
        &signature,
        version.as_deref(),
        release_tag.as_deref(),
        notes.as_deref(),
        Some(&principal.username),
    )
    .await?;
    crate::pg_notify::invalidate_all().await;
    Ok((StatusCode::CREATED, Json(release_json(&row))))
}

pub async fn store_uploaded_release(
    repository: &ClientRepository,
    installer: &[u8],
    signature: &[u8],
    version: Option<&str>,
    release_tag: Option<&str>,
    notes: Option<&str>,
    uploaded_by: Option<&str>,
) -> Result<ClientReleaseRow, (StatusCode, String)> {
    if installer.len() > MAX_INSTALLER_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "client release installer exceeds 16 MiB".to_string(),
        ));
    }
    verify_installer_signature(installer, signature).map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    let digest = sha256_hex(installer);
    if repository
        .get_client_release_by_sha256(&digest)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?
        .is_some()
    {
        return Err((
            StatusCode::CONFLICT,
            "a client release with this digest already exists".to_string(),
        ));
    }
    let version = version
        .map(str::trim)
        .filter(|value| valid_release_token(value))
        .map(str::to_string)
        .or_else(|| extract_installer_version(installer))
        .ok_or((
            StatusCode::BAD_REQUEST,
            "release version is required".to_string(),
        ))?;
    let release_tag = release_tag
        .map(str::trim)
        .filter(|value| valid_release_token(value.trim_start_matches('v')) || valid_release_token(value))
        .map(str::to_string)
        .unwrap_or_else(|| format!("v{version}"));
    let notes = notes
        .map(|value| value.trim().chars().take(500).collect::<String>())
        .filter(|value| !value.is_empty());
    let id = Uuid::new_v4().simple().to_string();
    let dir = releases_root().join(&id);
    let artifact_path = dir.join("player-client.sh");
    let signature_path = dir.join("player-client.sh.sig");
    write_release_file(&artifact_path, installer).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    write_release_file(&signature_path, signature).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    let row = ClientReleaseRow {
        id,
        version,
        release_tag,
        sha256: digest,
        artifact_path: artifact_path.to_string_lossy().to_string(),
        signature_path: signature_path.to_string_lossy().to_string(),
        uploaded_at: Utc::now().to_rfc3339(),
        uploaded_by: uploaded_by.map(str::to_string),
        notes,
    };
    if let Err(error) = repository.insert_client_release(&row).await {
        let _ = fs::remove_dir_all(&dir);
        log::error!("client release insert failed: {error}");
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        ));
    }
    if let Some(actor) = uploaded_by {
        let now = Utc::now().to_rfc3339();
        let _ = repository
            .record_audit_event(
                Some(actor),
                Some("admin"),
                "client_release_upload",
                Some(&row.id),
                "success",
                Some(&format!("sha256={} version={}", row.sha256, row.version)),
                &now,
            )
            .await;
    }
    Ok(row)
}

pub async fn delete_release(
    State(repository): State<ClientRepository>,
    axum::extract::Extension(principal): axum::extract::Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    require_manage_clients(&principal)?;
    require_writable()?;
    if !safe_id(&id) {
        return Err((StatusCode::BAD_REQUEST, "invalid release identifier".to_string()));
    }
    let release = repository
        .get_client_release(&id)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?
        .ok_or((StatusCode::NOT_FOUND, "client release not found".to_string()))?;
    if repository
        .release_referenced_by_active_rollout(&id)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?
    {
        return Err((
            StatusCode::CONFLICT,
            "client release is referenced by an active rollout".to_string(),
        ));
    }
    repository.delete_client_release(&id).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    if let Some(parent) = StdPath::new(&release.artifact_path).parent() {
        let _ = fs::remove_dir_all(parent);
    }
    audit(
        &repository,
        &principal,
        "client_release_delete",
        &id,
        &format!("sha256={}", release.sha256),
    )
    .await;
    crate::pg_notify::invalidate_all().await;
    Ok(Json(serde_json::json!({"deleted": true, "id": id})))
}

#[derive(Debug, Deserialize)]
pub struct UpdateRingRequest {
    pub update_ring: String,
}

#[derive(Debug, Deserialize)]
pub struct BulkUpdateRingRequest {
    pub client_ids: Vec<String>,
    pub update_ring: String,
}

pub async fn set_client_ring(
    State(repository): State<ClientRepository>,
    axum::extract::Extension(principal): axum::extract::Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
    Json(payload): Json<UpdateRingRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    require_manage_clients(&principal)?;
    require_writable()?;
    validate_client_identifier(&id)?;
    let ring = payload.update_ring.trim();
    if !valid_ring(ring) {
        return Err((
            StatusCode::BAD_REQUEST,
            "update_ring must be canary, stable, or pinned".to_string(),
        ));
    }
    let updated = repository
        .set_client_update_ring(&id, ring)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?;
    if !updated {
        return Err((StatusCode::NOT_FOUND, "client not found".to_string()));
    }
    audit(
        &repository,
        &principal,
        "client_update_ring",
        &id,
        &format!("update_ring={ring}"),
    )
    .await;
    crate::pg_notify::invalidate_client(&id).await;
    Ok(Json(serde_json::json!({"client_id": id, "update_ring": ring})))
}

pub async fn set_client_ring_bulk(
    State(repository): State<ClientRepository>,
    axum::extract::Extension(principal): axum::extract::Extension<crate::middleware::AuthenticatedPrincipal>,
    Json(payload): Json<BulkUpdateRingRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    require_manage_clients(&principal)?;
    require_writable()?;
    let ring = payload.update_ring.trim();
    if !valid_ring(ring) {
        return Err((
            StatusCode::BAD_REQUEST,
            "update_ring must be canary, stable, or pinned".to_string(),
        ));
    }
    if payload.client_ids.is_empty() || payload.client_ids.len() > 500 {
        return Err((
            StatusCode::BAD_REQUEST,
            "client_ids must contain 1 to 500 identifiers".to_string(),
        ));
    }
    let mut updated = Vec::new();
    for client_id in &payload.client_ids {
        validate_client_identifier(client_id)?;
        if repository
            .set_client_update_ring(client_id, ring)
            .await
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal server error".to_string(),
                )
            })?
        {
            audit(
                &repository,
                &principal,
                "client_update_ring",
                client_id,
                &format!("update_ring={ring} bulk=true"),
            )
            .await;
            crate::pg_notify::invalidate_client(client_id).await;
            updated.push(client_id.clone());
        }
    }
    Ok(Json(serde_json::json!({
        "update_ring": ring,
        "updated": updated.len(),
        "client_ids": updated,
    })))
}

pub async fn list_rollouts(
    State(repository): State<ClientRepository>,
    principal: Option<axum::extract::Extension<crate::middleware::AuthenticatedPrincipal>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let filter = crate::scope::filter_from_principal(
        &repository,
        principal.as_ref().map(|axum::extract::Extension(p)| p),
    )
    .await?;
    let rows = repository.list_client_rollouts().await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    let mut rollouts = Vec::new();
    for row in rows {
        if !filter.is_unrestricted() {
            let site_ok = row
                .site_filter
                .as_deref()
                .is_some_and(|site| filter.allows_client("", Some(site), None));
            let building_ok = row
                .building_filter
                .as_deref()
                .is_some_and(|building| filter.allows_client("", None, Some(building)));
            if !(site_ok || building_ok) {
                continue;
            }
        }
        rollouts.push(rollout_json(&repository, &row).await.map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?);
    }
    Ok(Json(serde_json::json!({ "rollouts": rollouts })))
}

#[derive(Debug, Deserialize)]
pub struct StartRolloutRequest {
    pub release_id: String,
    #[serde(default)]
    pub bake_hours: Option<i64>,
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default)]
    pub building: Option<String>,
}

fn normalize_filter(value: Option<String>) -> Option<String> {
    value.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.chars().take(64).collect())
        }
    })
}

pub async fn start_rollout(
    State(repository): State<ClientRepository>,
    axum::extract::Extension(principal): axum::extract::Extension<crate::middleware::AuthenticatedPrincipal>,
    Json(payload): Json<StartRolloutRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, String)> {
    require_manage_clients(&principal)?;
    require_writable()?;
    if !safe_id(&payload.release_id) {
        return Err((StatusCode::BAD_REQUEST, "invalid release identifier".to_string()));
    }
    if repository
        .get_client_release(&payload.release_id)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?
        .is_none()
    {
        return Err((StatusCode::NOT_FOUND, "client release not found".to_string()));
    }
    if repository
        .get_active_client_rollout()
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?
        .is_some()
    {
        return Err((
            StatusCode::CONFLICT,
            "another client rollout is already active".to_string(),
        ));
    }
    let hours = payload.bake_hours.unwrap_or_else(bake_hours).clamp(1, 24 * 14);
    let now = Utc::now();
    let row = ClientRolloutRow {
        id: Uuid::new_v4().simple().to_string(),
        release_id: payload.release_id,
        ring: "canary".to_string(),
        state: "baking".to_string(),
        started_at: Some(now.to_rfc3339()),
        bake_until: Some((now + Duration::hours(hours)).to_rfc3339()),
        batch_percent: 0,
        site_filter: normalize_filter(payload.site),
        building_filter: normalize_filter(payload.building),
        paused_reason: None,
        created_by: Some(principal.username.clone()),
        updated_at: now.to_rfc3339(),
    };
    repository.insert_client_rollout(&row).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    audit(
        &repository,
        &principal,
        "client_rollout_start",
        &row.id,
        &format!("release_id={} bake_hours={hours}", row.release_id),
    )
    .await;
    crate::pg_notify::invalidate_all().await;
    let body = rollout_json(&repository, &row).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    Ok((StatusCode::CREATED, Json(body)))
}

#[derive(Debug, Deserialize, Default)]
pub struct RolloutActionRequest {
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub batch_percent: Option<i32>,
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default)]
    pub building: Option<String>,
}

fn action_reason(payload: &RolloutActionRequest) -> Option<String> {
    payload.reason.as_deref().map(str::trim).filter(|value| !value.is_empty()).map(|value| {
        value.chars().take(500).collect()
    })
}

async fn load_rollout(
    repository: &ClientRepository,
    id: &str,
) -> Result<ClientRolloutRow, (StatusCode, String)> {
    if !safe_id(id) {
        return Err((StatusCode::BAD_REQUEST, "invalid rollout identifier".to_string()));
    }
    repository
        .get_client_rollout(id)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?
        .ok_or((StatusCode::NOT_FOUND, "client rollout not found".to_string()))
}

/// Pause an active rollout. PR F7 calls this when update health fails.
pub async fn pause_rollout(
    repository: &ClientRepository,
    rollout_id: &str,
    reason: &str,
    actor: Option<&str>,
    role: Option<&str>,
) -> Result<ClientRolloutRow, String> {
    let mut row = repository
        .get_client_rollout(rollout_id)
        .await?
        .ok_or_else(|| "client rollout not found".to_string())?;
    if row.state == "paused" {
        return Ok(row);
    }
    if !rollout_is_active(&row.state) {
        return Err("client rollout cannot be paused from its current state".to_string());
    }
    row.state = "paused".to_string();
    row.paused_reason = Some(reason.chars().take(500).collect());
    row.updated_at = Utc::now().to_rfc3339();
    repository.update_client_rollout(&row).await?;
    let now = Utc::now().to_rfc3339();
    let _ = repository
        .record_audit_event(
            actor,
            role,
            "client_rollout_pause",
            Some(rollout_id),
            "success",
            row.paused_reason.as_deref(),
            &now,
        )
        .await;
    crate::pg_notify::invalidate_all().await;
    Ok(row)
}

pub async fn pause_rollout_handler(
    State(repository): State<ClientRepository>,
    axum::extract::Extension(principal): axum::extract::Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
    Json(payload): Json<RolloutActionRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    require_manage_clients(&principal)?;
    require_writable()?;
    let reason = action_reason(&payload).unwrap_or_else(|| "paused by admin".to_string());
    let row = pause_rollout(
        &repository,
        &id,
        &reason,
        Some(&principal.username),
        Some(&principal.role),
    )
    .await
    .map_err(|error| {
        if error.contains("not found") {
            (StatusCode::NOT_FOUND, error)
        } else {
            (StatusCode::CONFLICT, error)
        }
    })?;
    let body = rollout_json(&repository, &row).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    Ok(Json(body))
}

pub async fn resume_rollout(
    State(repository): State<ClientRepository>,
    axum::extract::Extension(principal): axum::extract::Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    require_manage_clients(&principal)?;
    require_writable()?;
    let mut row = load_rollout(&repository, &id).await?;
    if row.state != "paused" {
        return Err((
            StatusCode::CONFLICT,
            "only a paused rollout can be resumed".to_string(),
        ));
    }
    row.state = if row.batch_percent > 0 {
        "rolling".to_string()
    } else {
        "baking".to_string()
    };
    row.paused_reason = None;
    row.updated_at = Utc::now().to_rfc3339();
    repository.update_client_rollout(&row).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    audit(
        &repository,
        &principal,
        "client_rollout_resume",
        &row.id,
        &format!("state={}", row.state),
    )
    .await;
    crate::pg_notify::invalidate_all().await;
    let body = rollout_json(&repository, &row).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    Ok(Json(body))
}

pub async fn cancel_rollout(
    State(repository): State<ClientRepository>,
    axum::extract::Extension(principal): axum::extract::Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
    Json(payload): Json<RolloutActionRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    require_manage_clients(&principal)?;
    require_writable()?;
    let mut row = load_rollout(&repository, &id).await?;
    if matches!(row.state.as_str(), "completed" | "cancelled") {
        return Err((
            StatusCode::CONFLICT,
            "client rollout is already finished".to_string(),
        ));
    }
    row.state = "cancelled".to_string();
    row.paused_reason = action_reason(&payload);
    row.updated_at = Utc::now().to_rfc3339();
    repository.update_client_rollout(&row).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    audit(
        &repository,
        &principal,
        "client_rollout_cancel",
        &row.id,
        row.paused_reason.as_deref().unwrap_or("cancelled"),
    )
    .await;
    crate::pg_notify::invalidate_all().await;
    let body = rollout_json(&repository, &row).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    Ok(Json(body))
}

fn next_batch_percent(current: i32) -> i32 {
    BATCH_STEPS
        .iter()
        .copied()
        .find(|step| *step > current)
        .unwrap_or(100)
}

pub async fn canary_health_gate(
    repository: &ClientRepository,
    rollout: &ClientRolloutRow,
) -> Result<(bool, serde_json::Value), String> {
    let release = repository
        .get_client_release(&rollout.release_id)
        .await?
        .ok_or_else(|| "client release not found".to_string())?;
    let clients = repository.list_client_update_targets().await?;
    let online_after = Utc::now() - Duration::seconds(crate::checkin::online_threshold_secs());
    let mut checked = 0usize;
    let mut failures = Vec::new();
    for client in clients {
        if client.is_virtual || !client.enrolled || client.update_ring != "canary" {
            continue;
        }
        if !matches_filter(client.site.as_deref(), rollout.site_filter.as_deref())
            || !matches_filter(client.building.as_deref(), rollout.building_filter.as_deref())
        {
            continue;
        }
        checked += 1;
        let online = chrono::DateTime::parse_from_rfc3339(&client.last_seen)
            .map(|stamp| stamp.with_timezone(&Utc) >= online_after)
            .unwrap_or(false);
        if !online {
            failures.push(format!("{} offline", client.id));
            continue;
        }
        if !versions_match(client.version.as_deref(), &release) {
            failures.push(format!("{} version", client.id));
            continue;
        }
        let displays = repository.list_client_displays(&client.id).await?.2;
        let healthy = !displays.is_empty()
            && displays.iter().all(|display| {
                matches!(display.health.as_deref(), Some("ok") | Some("sleeping"))
            });
        if !healthy {
            failures.push(format!("{} health", client.id));
            continue;
        }
        if client_update_failed(client.last_update_result.as_deref(), Some(&release.version)) {
            failures.push(format!("{} rolled back", client.id));
        }
    }
    Ok((
        failures.is_empty(),
        serde_json::json!({
            "ok": failures.is_empty(),
            "checked": checked,
            "failures": failures,
        }),
    ))
}

pub async fn promote_rollout(
    State(repository): State<ClientRepository>,
    axum::extract::Extension(principal): axum::extract::Extension<crate::middleware::AuthenticatedPrincipal>,
    Path(id): Path<String>,
    Json(payload): Json<RolloutActionRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    require_manage_clients(&principal)?;
    require_writable()?;
    let mut row = load_rollout(&repository, &id).await?;
    if let Some(site) = normalize_filter(payload.site.clone()) {
        row.site_filter = Some(site);
    }
    if let Some(building) = normalize_filter(payload.building.clone()) {
        row.building_filter = Some(building);
    }
    match row.state.as_str() {
        "baking" | "canary" => {
            let (ok, gate) = canary_health_gate(&repository, &row).await.map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal server error".to_string(),
                )
            })?;
            if !ok {
                return Err((
                    StatusCode::CONFLICT,
                    format!("canary health gate failed: {gate}"),
                ));
            }
            row.state = "rolling".to_string();
            row.ring = "stable".to_string();
            row.batch_percent = payload.batch_percent.unwrap_or(BATCH_STEPS[0]).clamp(1, 100);
        }
        "rolling" => {
            row.batch_percent = payload
                .batch_percent
                .unwrap_or_else(|| next_batch_percent(row.batch_percent))
                .clamp(1, 100);
            if row.batch_percent >= 100 {
                row.state = "completed".to_string();
            }
        }
        _ => {
            return Err((
                StatusCode::CONFLICT,
                "client rollout cannot be promoted from its current state".to_string(),
            ));
        }
    }
    row.updated_at = Utc::now().to_rfc3339();
    repository.update_client_rollout(&row).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    audit(
        &repository,
        &principal,
        "client_rollout_promote",
        &row.id,
        &format!("state={} batch_percent={}", row.state, row.batch_percent),
    )
    .await;
    crate::pg_notify::invalidate_all().await;
    let body = rollout_json(&repository, &row).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    Ok(Json(body))
}

pub async fn progression_tick(repository: &ClientRepository) -> Result<usize, String> {
    let Some(mut row) = repository.get_active_client_rollout().await? else {
        return Ok(0);
    };
    if row.state == "paused" {
        return Ok(0);
    }
    let mut changed = 0usize;
    if row.state == "baking" || row.state == "canary" {
        let bake_done = row
            .bake_until
            .as_deref()
            .and_then(|until| chrono::DateTime::parse_from_rfc3339(until).ok())
            .map(|stamp| stamp.with_timezone(&Utc) <= Utc::now())
            .unwrap_or(false);
        if bake_done {
            let (ok, _) = canary_health_gate(repository, &row).await?;
            if ok {
                row.state = "rolling".to_string();
                row.ring = "stable".to_string();
                row.batch_percent = BATCH_STEPS[0];
                row.updated_at = Utc::now().to_rfc3339();
                repository.update_client_rollout(&row).await?;
                let now = Utc::now().to_rfc3339();
                let _ = repository
                    .record_audit_event(
                        Some("system"),
                        Some("system"),
                        "client_rollout_promote",
                        Some(&row.id),
                        "success",
                        Some("bake window complete"),
                        &now,
                    )
                    .await;
                changed += 1;
            }
        }
    } else if row.state == "rolling" {
        let release = repository.get_client_release(&row.release_id).await?;
        if let Some(release) = release {
            let clients = repository.list_client_update_targets().await?;
            let pending = clients.iter().any(|client| {
                if client.is_virtual || !client.enrolled || client.update_ring != "stable" {
                    return false;
                }
                if !matches_filter(client.site.as_deref(), row.site_filter.as_deref())
                    || !matches_filter(client.building.as_deref(), row.building_filter.as_deref())
                {
                    return false;
                }
                client_in_batch(&client.id, row.batch_percent)
                    && !versions_match(client.version.as_deref(), &release)
            });
            if !pending {
                let next = next_batch_percent(row.batch_percent);
                row.batch_percent = next;
                if next >= 100 {
                    row.state = "completed".to_string();
                }
                row.updated_at = Utc::now().to_rfc3339();
                repository.update_client_rollout(&row).await?;
                let now = Utc::now().to_rfc3339();
                let _ = repository
                    .record_audit_event(
                        Some("system"),
                        Some("system"),
                        "client_rollout_promote",
                        Some(&row.id),
                        "success",
                        Some(&format!("batch_percent={}", row.batch_percent)),
                        &now,
                    )
                    .await;
                changed += 1;
            }
        }
    }
    if changed > 0 {
        crate::pg_notify::invalidate_all().await;
    }
    Ok(changed)
}

pub async fn run_rollout_loop(repository: ClientRepository) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
    loop {
        interval.tick().await;
        if crate::maintenance::writes_paused() {
            continue;
        }
        let _ = crate::advisory_lock::try_with_job_lock_for_repo(
            &repository,
            JOB_CLIENT_ROLLOUT,
            || async {
                if let Err(error) = progression_tick(&repository).await {
                    log::warn!("client rollout tick failed: {error}");
                }
            },
        )
        .await;
    }
}

pub fn upload_body_limit() -> DefaultBodyLimit {
    DefaultBodyLimit::max(MAX_INSTALLER_BYTES + MAX_SIGNATURE_BYTES + 64 * 1024)
}

fn parse_update_result(raw: Option<&str>) -> Option<serde_json::Value> {
    raw.and_then(|text| serde_json::from_str(text).ok())
}

fn client_rolled_back(raw: Option<&str>) -> bool {
    parse_update_result(raw)
        .and_then(|value| value.get("rolled_back").and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
}

fn client_update_failed(raw: Option<&str>, attempted_version: Option<&str>) -> bool {
    let Some(value) = parse_update_result(raw) else {
        return false;
    };
    if value.get("pending").and_then(serde_json::Value::as_bool) == Some(true) {
        return false;
    }
    let rolled_back = value
        .get("rolled_back")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let ok = value.get("ok").and_then(serde_json::Value::as_bool);
    let verified = value.get("verified").and_then(serde_json::Value::as_bool);
    let failed = rolled_back || ok == Some(false) || verified == Some(false) && ok != Some(true);
    if !failed {
        return false;
    }
    if let (Some(expected), Some(attempted)) = (
        attempted_version,
        value.get("attempted_version").and_then(serde_json::Value::as_str),
    ) {
        return attempted == expected || attempted.trim_start_matches('v') == expected.trim_start_matches('v');
    }
    true
}

pub fn sanitize_update_result(value: &serde_json::Value) -> Option<serde_json::Value> {
    let object = value.as_object()?;
    let mut result = serde_json::Map::new();
    for key in [
        "ok",
        "updated",
        "verified",
        "rolled_back",
        "pending",
        "loop_guard",
        "restored_healthy",
    ] {
        if let Some(flag) = object.get(key).and_then(serde_json::Value::as_bool) {
            result.insert(key.to_string(), serde_json::Value::Bool(flag));
        }
    }
    for key in [
        "from_version",
        "attempted_version",
        "reason",
        "error",
        "sha256",
        "command_id",
        "started_at",
        "finished_at",
        "verified_at",
        "rolled_back_at",
    ] {
        if let Some(text) = object.get(key).and_then(serde_json::Value::as_str) {
            result.insert(
                key.to_string(),
                serde_json::Value::String(text.chars().take(400).collect()),
            );
        }
    }
    if result.is_empty() {
        None
    } else {
        Some(serde_json::Value::Object(result))
    }
}

pub async fn ingest_client_update_result(
    repository: &ClientRepository,
    client_id: &str,
    result: &serde_json::Value,
    now: &str,
) -> Result<(), String> {
    let Some(sanitized) = sanitize_update_result(result) else {
        return Ok(());
    };
    let result_json = serde_json::to_string(&sanitized).map_err(|error| error.to_string())?;
    let active = repository.get_active_client_rollout().await?;
    let rollout_id = active.as_ref().map(|row| row.id.as_str());
    let release_id = active.as_ref().map(|row| row.release_id.as_str());
    let command_id = sanitized
        .get("command_id")
        .and_then(serde_json::Value::as_str);
    let attempt_id = format!(
        "{}:{}",
        client_id,
        sanitized
            .get("finished_at")
            .or_else(|| sanitized.get("started_at"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or(now)
    );
    let changed = repository
        .persist_client_update_result(
            client_id,
            &result_json,
            now,
            &attempt_id,
            rollout_id,
            release_id,
            command_id,
            sanitized.get("ok").and_then(serde_json::Value::as_bool),
            sanitized.get("verified").and_then(serde_json::Value::as_bool),
            sanitized
                .get("rolled_back")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            sanitized.get("from_version").and_then(serde_json::Value::as_str),
            sanitized
                .get("attempted_version")
                .and_then(serde_json::Value::as_str),
            sanitized
                .get("reason")
                .or_else(|| sanitized.get("error"))
                .and_then(serde_json::Value::as_str),
        )
        .await?;
    if !changed {
        return Ok(());
    }
    let failed = client_update_failed(Some(&result_json), None);
    if failed {
        if let Some(rollout) = active {
            if rollout.state != "paused" {
                let attempted = sanitized
                    .get("attempted_version")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown");
                let reason_detail = sanitized
                    .get("reason")
                    .or_else(|| sanitized.get("error"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("update failed");
                let reason = format!(
                    "auto-paused after client {} reported {} for {}: {}",
                    client_id,
                    if sanitized.get("rolled_back").and_then(serde_json::Value::as_bool) == Some(true)
                    {
                        "rollback"
                    } else {
                        "update failure"
                    },
                    attempted,
                    reason_detail
                );
                let _ = pause_rollout(
                    repository,
                    &rollout.id,
                    &reason,
                    Some("system"),
                    Some("system"),
                )
                .await;
            }
        }
        crate::pg_notify::invalidate_all().await;
    }
    Ok(())
}

pub async fn attach_last_update_results(
    repository: &ClientRepository,
    clients: &mut [crate::api::ConnectedClientInfo],
) {
    let Ok(rows) = repository.list_client_last_update_results().await else {
        return;
    };
    let map: std::collections::HashMap<_, _> = rows.into_iter().collect();
    for client in clients {
        if let Some(raw) = map.get(&client.id).and_then(|value| value.as_deref()) {
            client.last_update_result = parse_update_result(Some(raw));
        }
    }
}

pub async fn attach_update_rings(
    repository: &ClientRepository,
    clients: &mut [crate::api::ConnectedClientInfo],
) {
    let Ok(rows) = repository.list_client_update_rings().await else {
        return;
    };
    let map: std::collections::HashMap<_, _> = rows.into_iter().collect();
    for client in clients {
        if let Some(ring) = map.get(&client.id) {
            client.update_ring = Some(ring.clone());
        } else if client.update_ring.is_none() && !client.id.starts_with("server-") {
            client.update_ring = Some("stable".to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_bucket_is_deterministic_and_bounded() {
        let first = client_batch_bucket("display-01");
        assert_eq!(first, client_batch_bucket("display-01"));
        assert!(first < 100);
        assert_ne!(client_batch_bucket("display-01"), client_batch_bucket("display-02"));
    }

    #[test]
    fn installer_version_is_read_from_stamped_default() {
        let script = b"#!/bin/bash\nVERSION=\"${RIPLEY_CLIENT_VERSION:-0.1.22-rc.24}\"\n";
        assert_eq!(
            extract_installer_version(script).as_deref(),
            Some("0.1.22-rc.24")
        );
    }

    fn admin() -> crate::middleware::AuthenticatedPrincipal {
        crate::middleware::AuthenticatedPrincipal {
            username: "fleet-admin".into(),
            role: "admin".into(),
        }
    }

    fn installer_bytes(version: &str) -> Vec<u8> {
        format!("#!/bin/bash\nVERSION=\"${{RIPLEY_CLIENT_VERSION:-{version}}}\"\necho {version}\n").into_bytes()
    }

    fn sign_bytes(pkcs8: &[u8], message: &[u8]) -> Vec<u8> {
        ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8)
            .expect("test key")
            .sign(message)
            .as_ref()
            .to_vec()
    }

    fn public_pem(pkcs8: &[u8]) -> String {
        use ring::signature::KeyPair;
        let pair = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8).expect("test key");
        crate::addon_pkg::crypto::public_key_to_spki_pem(pair.public_key().as_ref())
    }

    async fn register_enrolled(
        repository: &ClientRepository,
        client_id: &str,
        token: &str,
        version: &str,
        ring: &str,
    ) {
        let store = repository.postgres_store();
        store
            .register_client(
                &crate::records::ClientRegistration {
                    id: client_id.into(),
                    name: client_id.into(),
                    address: "10.0.0.8".into(),
                    role: "player".into(),
                    version: Some(version.into()),
                    uptime_seconds: Some(10),
                    cpu_usage: Some(1.0),
                    cpu_temp: None,
                    memory_used: Some(1),
                    memory_total: Some(2),
                    disk_used: Some(1),
                    disk_total: Some(2),
                    active_layout_id: None,
                    last_seen: Utc::now().to_rfc3339(),
                    last_command_result: None,
                    last_command_at: None,
                    installer_detected_max_displays: Some(1),
                    touch_binding: None,
                    theme: None,
                    max_displays: Some(1),
                    client_auth_token_hash: Some(crate::heartbeat_buffer::hash_client_auth_token(token)),
                },
                &[crate::records::ClientDisplayRegistration {
                    display_index: 0,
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
                }],
            )
            .await
            .expect("register");
        store.set_client_enrolled(client_id).await.expect("enroll");
        repository
            .set_client_update_ring(client_id, ring)
            .await
            .expect("ring");
        store
            .persist_display_watchdog_health(
                client_id,
                &[crate::display_watchdog::WatchdogDisplayHealth {
                    display_index: 0,
                    health: "ok".into(),
                    health_since: Some(Utc::now().to_rfc3339()),
                    last_recovery_at: None,
                    reason: None,
                }],
            )
            .await
            .expect("health");
    }

    #[tokio::test]
    async fn client_update_rings_releases_and_rollouts() {
        let _env_lock = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        let data_root = std::env::temp_dir().join(format!("screentra-rings-{}", Uuid::new_v4()));
        let static_root = data_root.join("static");
        fs::create_dir_all(static_root.join("install")).unwrap();
        let old_data = std::env::var("SIGNAGE_DATA_DIR").ok();
        let old_static = std::env::var("SIGNAGE_STATIC_DIR").ok();
        let old_pub = std::env::var("SIGNAGE_CLIENT_UPDATE_PUBLIC_KEY").ok();
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_root);
            std::env::set_var("SIGNAGE_STATIC_DIR", &static_root);
        }

        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pub_path = data_root.join("client-update.pub");
        fs::write(&pub_path, public_pem(pkcs8.as_ref())).unwrap();
        unsafe {
            std::env::set_var("SIGNAGE_CLIENT_UPDATE_PUBLIC_KEY", &pub_path);
        }

        let legacy = installer_bytes("0.1.21");
        let legacy_sig = sign_bytes(pkcs8.as_ref(), &legacy);
        fs::write(static_root.join("install/player-client.sh"), &legacy).unwrap();
        fs::write(static_root.join("install/player-client.sh.sig"), &legacy_sig).unwrap();

        let repository = crate::test_db::repo().await;
        let versions = repository
            .postgres_store()
            .list_schema_migrations()
            .await
            .unwrap();
        assert!(versions.iter().any(|version| version == "0037_client_update_rings"));

        seed_served_client_release(&repository).await.expect("seed");
        let token = "t".repeat(32);
        register_enrolled(&repository, "ring-stable", &token, "0.1.21", "stable").await;
        register_enrolled(&repository, "ring-canary", &"c".repeat(32), "0.1.21", "canary").await;
        register_enrolled(&repository, "ring-pinned", &"p".repeat(32), "0.1.21", "pinned").await;

        let legacy_check = update_check_payload(&repository, "ring-stable", &sha256_hex(&legacy), Some("0.1.21"))
            .await
            .expect("legacy check");
        assert_eq!(legacy_check["update_required"], false);
        assert_eq!(legacy_check["artifact_url"], "/install/player-client.sh");
        assert_eq!(legacy_check["sha256"], sha256_hex(&legacy));

        let bad_sig = store_uploaded_release(
            &repository,
            &installer_bytes("0.1.22"),
            &[0u8; 64],
            Some("0.1.22"),
            Some("v0.1.22"),
            None,
            Some("fleet-admin"),
        )
        .await
        .expect_err("bad signature");
        assert_eq!(bad_sig.0, StatusCode::BAD_REQUEST);

        let oversized = vec![b'x'; MAX_INSTALLER_BYTES + 1];
        let oversized_sig = sign_bytes(pkcs8.as_ref(), &oversized);
        let too_big = store_uploaded_release(
            &repository,
            &oversized,
            &oversized_sig,
            Some("0.1.22"),
            Some("v0.1.22"),
            None,
            Some("fleet-admin"),
        )
        .await
        .expect_err("size");
        assert_eq!(too_big.0, StatusCode::PAYLOAD_TOO_LARGE);

        let next = installer_bytes("0.1.22");
        let next_sig = sign_bytes(pkcs8.as_ref(), &next);
        let release = store_uploaded_release(
            &repository,
            &next,
            &next_sig,
            Some("0.1.22"),
            Some("v0.1.22"),
            Some("fleet test"),
            Some("fleet-admin"),
        )
        .await
        .expect("upload");
        assert_eq!(release.sha256, sha256_hex(&next));

        let started = start_rollout(
            State(repository.clone()),
            axum::extract::Extension(admin()),
            Json(StartRolloutRequest {
                release_id: release.id.clone(),
                bake_hours: Some(24),
                site: None,
                building: None,
            }),
        )
        .await
        .expect("start")
        .1
        .0;
        assert_eq!(started["state"], "baking");
        let rollout_id = started["id"].as_str().unwrap().to_string();

        let canary_check = update_check_payload(&repository, "ring-canary", &sha256_hex(&legacy), Some("0.1.21"))
            .await
            .unwrap();
        assert_eq!(canary_check["update_required"], true);
        assert_eq!(canary_check["sha256"], release.sha256);

        let stable_during_bake = update_check_payload(&repository, "ring-stable", &sha256_hex(&legacy), Some("0.1.21"))
            .await
            .unwrap();
        assert_eq!(stable_during_bake["sha256"], sha256_hex(&legacy));

        let pinned = update_check_payload(&repository, "ring-pinned", &sha256_hex(&legacy), Some("0.1.21"))
            .await
            .unwrap();
        assert_eq!(pinned["update_required"], false);

        let newer = update_check_payload(&repository, "ring-canary", &sha256_hex(&legacy), Some("0.1.23"))
            .await
            .unwrap();
        assert_eq!(newer["update_required"], false);

        let blocked = promote_rollout(
            State(repository.clone()),
            axum::extract::Extension(admin()),
            Path(rollout_id.clone()),
            Json(RolloutActionRequest::default()),
        )
        .await
        .expect_err("health gate");
        assert_eq!(blocked.0, StatusCode::CONFLICT);

        repository
            .postgres_store()
            .db()
            .await
            .unwrap()
            .execute(
                "UPDATE clients SET version=$1 WHERE id=$2",
                &[&"0.1.22", &"ring-canary"],
            )
            .await
            .unwrap();

        let promoted = promote_rollout(
            State(repository.clone()),
            axum::extract::Extension(admin()),
            Path(rollout_id.clone()),
            Json(RolloutActionRequest {
                batch_percent: Some(100),
                ..RolloutActionRequest::default()
            }),
        )
        .await
        .expect("promote")
        .0;
        assert_eq!(promoted["state"], "rolling");
        assert_eq!(promoted["batch_percent"], 100);

        let stable_rolling = update_check_payload(&repository, "ring-stable", &sha256_hex(&legacy), Some("0.1.21"))
            .await
            .unwrap();
        assert_eq!(stable_rolling["sha256"], release.sha256);
        assert!(client_in_batch("ring-stable", 100));
        assert!(!client_in_batch("ring-stable", 0));

        pause_rollout(&repository, &rollout_id, "manual pause", Some("fleet-admin"), Some("admin"))
            .await
            .expect("pause");
        let _ = resume_rollout(
            State(repository.clone()),
            axum::extract::Extension(admin()),
            Path(rollout_id.clone()),
        )
        .await
        .expect("resume");

        let in_use = delete_release(
            State(repository.clone()),
            axum::extract::Extension(admin()),
            Path(release.id.clone()),
        )
        .await
        .expect_err("active rollout");
        assert_eq!(in_use.0, StatusCode::CONFLICT);

        let _ = cancel_rollout(
            State(repository.clone()),
            axum::extract::Extension(admin()),
            Path(rollout_id.clone()),
            Json(RolloutActionRequest {
                reason: Some("done testing".into()),
                ..RolloutActionRequest::default()
            }),
        )
        .await
        .expect("cancel");

        let _ = set_client_ring(
            State(repository.clone()),
            axum::extract::Extension(admin()),
            Path("ring-stable".into()),
            Json(UpdateRingRequest {
                update_ring: "pinned".into(),
            }),
        )
        .await
        .expect("set ring");

        let events = repository.list_audit_events(50).await.unwrap();
        assert!(events.iter().any(|event| event.event_type == "client_release_upload"));
        assert!(events.iter().any(|event| event.event_type == "client_rollout_start"));
        assert!(events.iter().any(|event| event.event_type == "client_rollout_pause"));
        assert!(events.iter().any(|event| event.event_type == "client_update_ring"));

        unsafe {
            match old_data {
                Some(value) => std::env::set_var("SIGNAGE_DATA_DIR", value),
                None => std::env::remove_var("SIGNAGE_DATA_DIR"),
            }
            match old_static {
                Some(value) => std::env::set_var("SIGNAGE_STATIC_DIR", value),
                None => std::env::remove_var("SIGNAGE_STATIC_DIR"),
            }
            match old_pub {
                Some(value) => std::env::set_var("SIGNAGE_CLIENT_UPDATE_PUBLIC_KEY", value),
                None => std::env::remove_var("SIGNAGE_CLIENT_UPDATE_PUBLIC_KEY"),
            }
        }
        let _ = fs::remove_dir_all(&data_root);
    }

    #[tokio::test]
    async fn client_update_rollback_pauses_rollout_and_hides_paused_release() {
        let _env_lock = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        let data_root = std::env::temp_dir().join(format!("screentra-rollback-{}", Uuid::new_v4()));
        let static_root = data_root.join("static");
        fs::create_dir_all(static_root.join("install")).unwrap();
        let old_data = std::env::var("SIGNAGE_DATA_DIR").ok();
        let old_static = std::env::var("SIGNAGE_STATIC_DIR").ok();
        let old_pub = std::env::var("SIGNAGE_CLIENT_UPDATE_PUBLIC_KEY").ok();
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_root);
            std::env::set_var("SIGNAGE_STATIC_DIR", &static_root);
        }

        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pub_path = data_root.join("client-update.pub");
        fs::write(&pub_path, public_pem(pkcs8.as_ref())).unwrap();
        unsafe {
            std::env::set_var("SIGNAGE_CLIENT_UPDATE_PUBLIC_KEY", &pub_path);
        }

        let legacy = installer_bytes("0.1.21");
        let legacy_sig = sign_bytes(pkcs8.as_ref(), &legacy);
        fs::write(static_root.join("install/player-client.sh"), &legacy).unwrap();
        fs::write(static_root.join("install/player-client.sh.sig"), &legacy_sig).unwrap();

        let repository = crate::test_db::repo().await;
        let versions = repository
            .postgres_store()
            .list_schema_migrations()
            .await
            .unwrap();
        assert!(versions.iter().any(|version| version == "0038_client_update_results"));

        seed_served_client_release(&repository).await.expect("seed");
        register_enrolled(&repository, "rollback-canary", &"r".repeat(32), "0.1.21", "canary").await;
        register_enrolled(&repository, "rollback-stable", &"s".repeat(32), "0.1.21", "stable").await;

        let next = installer_bytes("0.1.22");
        let next_sig = sign_bytes(pkcs8.as_ref(), &next);
        let release = store_uploaded_release(
            &repository,
            &next,
            &next_sig,
            Some("0.1.22"),
            Some("v0.1.22"),
            Some("rollback test"),
            Some("fleet-admin"),
        )
        .await
        .expect("upload");
        let started = start_rollout(
            State(repository.clone()),
            axum::extract::Extension(admin()),
            Json(StartRolloutRequest {
                release_id: release.id.clone(),
                bake_hours: Some(24),
                site: None,
                building: None,
            }),
        )
        .await
        .expect("start")
        .1
        .0;
        let rollout_id = started["id"].as_str().unwrap().to_string();

        let offered = update_check_payload(&repository, "rollback-canary", &sha256_hex(&legacy), Some("0.1.21"))
            .await
            .unwrap();
        assert_eq!(offered["sha256"], release.sha256);

        ingest_client_update_result(
            &repository,
            "rollback-canary",
            &serde_json::json!({
                "ok": false,
                "verified": false,
                "rolled_back": true,
                "from_version": "0.1.21",
                "attempted_version": "0.1.22",
                "reason": "post-update heartbeat verification timed out",
                "command_id": "cmd-rollback",
                "finished_at": "2026-12-27T00:00:00Z",
                "secret": "drop-me"
            }),
            "2026-12-27T00:00:01Z",
        )
        .await
        .expect("ingest");

        let paused = repository.get_client_rollout(&rollout_id).await.unwrap().unwrap();
        assert_eq!(paused.state, "paused");
        assert!(paused
            .paused_reason
            .as_deref()
            .unwrap_or("")
            .contains("rollback-canary"));
        assert!(paused
            .paused_reason
            .as_deref()
            .unwrap_or("")
            .contains("0.1.22"));

        ingest_client_update_result(
            &repository,
            "rollback-canary",
            &serde_json::json!({
                "ok": false,
                "rolled_back": true,
                "from_version": "0.1.21",
                "attempted_version": "0.1.22",
                "reason": "second report",
                "finished_at": "2026-12-27T00:00:02Z"
            }),
            "2026-12-27T00:00:03Z",
        )
        .await
        .expect("idempotent ingest");
        let still_paused = repository.get_client_rollout(&rollout_id).await.unwrap().unwrap();
        assert_eq!(still_paused.state, "paused");

        let hidden = update_check_payload(&repository, "rollback-canary", &sha256_hex(&legacy), Some("0.1.21"))
            .await
            .unwrap();
        assert_eq!(hidden["sha256"], sha256_hex(&legacy));
        assert_eq!(hidden["update_required"], false);

        let stored = repository
            .list_client_last_update_results()
            .await
            .unwrap()
            .into_iter()
            .find(|(id, _)| id == "rollback-canary")
            .and_then(|(_, raw)| raw)
            .expect("stored result");
        assert!(stored.contains("rolled_back"));
        assert!(!stored.contains("drop-me"));

        let old_client = update_check_payload(&repository, "rollback-stable", &sha256_hex(&legacy), Some("0.1.21"))
            .await
            .unwrap();
        assert_eq!(old_client["sha256"], sha256_hex(&legacy));

        let events = repository.list_audit_events(50).await.unwrap();
        assert!(events.iter().any(|event| event.event_type == "client_rollout_pause"));

        let (gate_ok, gate) = canary_health_gate(&repository, &still_paused).await.unwrap();
        assert!(!gate_ok);
        assert!(gate["failures"].as_array().unwrap().iter().any(|item| {
            item.as_str().unwrap_or("").contains("rollback-canary")
        }));

        unsafe {
            match old_data {
                Some(value) => std::env::set_var("SIGNAGE_DATA_DIR", value),
                None => std::env::remove_var("SIGNAGE_DATA_DIR"),
            }
            match old_static {
                Some(value) => std::env::set_var("SIGNAGE_STATIC_DIR", value),
                None => std::env::remove_var("SIGNAGE_STATIC_DIR"),
            }
            match old_pub {
                Some(value) => std::env::set_var("SIGNAGE_CLIENT_UPDATE_PUBLIC_KEY", value),
                None => std::env::remove_var("SIGNAGE_CLIENT_UPDATE_PUBLIC_KEY"),
            }
        }
        let _ = fs::remove_dir_all(&data_root);
    }

    #[test]
    fn old_register_payload_without_update_result_still_parses() {
        let parsed: crate::api::ClientRegisterRequest = serde_json::from_value(serde_json::json!({
            "client_id": "legacy-client",
            "hostname": "legacy",
            "client_agent": true
        }))
        .expect("legacy register");
        let _ = parsed;
        assert!(sanitize_update_result(&serde_json::json!({"secret": "x"})).is_none());
    }
}
