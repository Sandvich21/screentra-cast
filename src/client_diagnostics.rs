//! Player diagnostics bundles uploaded by `pull_logs`.
//!
//! Bundles live under `$SIGNAGE_DATA_DIR/client-diagnostics/<client_id>/` with
//! UUID filenames. Metadata is stored in `client_diagnostics_bundles`. The
//! existing dashboard `/api/clients/diagnostics` JSON reports are unchanged.

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{Duration, Utc};
use flate2::read::GzDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path as StdPath, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use uuid::Uuid;

use crate::api::{
    require_client_command_token, validate_client_identifier, ClientRepository,
};

pub const MAX_BUNDLE_BYTES: usize = 5 * 1024 * 1024;
const MAX_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
const MAX_BUNDLES_PER_CLIENT: i64 = 10;
const RETENTION_DAYS: i64 = 7;
const UPLOAD_RATE_LIMIT: u32 = 6;
const UPLOAD_RATE_WINDOW_SECS: u64 = 60;

#[derive(Debug, Deserialize, Default)]
pub struct DiagnosticsBundleQuery {
    pub command_id: Option<String>,
}

fn diagnostics_root() -> PathBuf {
    crate::storage::signage_data_dir().join("client-diagnostics")
}

fn safe_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && !value.contains("..")
}

fn bundle_dir(client_id: &str) -> Result<PathBuf, (StatusCode, String)> {
    if !safe_component(client_id) {
        return Err((StatusCode::BAD_REQUEST, "invalid client identifier".to_string()));
    }
    Ok(diagnostics_root().join(client_id))
}

fn bundle_path(client_id: &str, filename: &str) -> Result<PathBuf, (StatusCode, String)> {
    if !safe_component(filename) || !filename.ends_with(".tar.gz") {
        return Err((StatusCode::BAD_REQUEST, "invalid diagnostics filename".to_string()));
    }
    Ok(bundle_dir(client_id)?.join(filename))
}

pub fn validate_gzip_bundle(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 2 || bytes[0] != 0x1f || bytes[1] != 0x8b {
        return Err("diagnostics bundle must be gzip".to_string());
    }
    if bytes.len() > MAX_BUNDLE_BYTES {
        return Err("diagnostics bundle exceeds 5 MiB".to_string());
    }
    let mut decoder = GzDecoder::new(bytes);
    let mut buffer = [0u8; 8192];
    let mut total = 0usize;
    loop {
        let read = decoder
            .read(&mut buffer)
            .map_err(|_| "diagnostics bundle is not valid gzip".to_string())?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read);
        if total > MAX_DECOMPRESSED_BYTES {
            return Err("diagnostics bundle expands beyond its bound".to_string());
        }
    }
    if total == 0 {
        return Err("diagnostics bundle is empty".to_string());
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn upload_rate_state() -> &'static Mutex<HashMap<String, (Instant, u32)>> {
    static STATE: OnceLock<Mutex<HashMap<String, (Instant, u32)>>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn allow_upload(client_id: &str) -> bool {
    let mut state = upload_rate_state().lock().unwrap_or_else(|poison| poison.into_inner());
    let now = Instant::now();
    let entry = state.entry(client_id.to_string()).or_insert((now, 0));
    if now.duration_since(entry.0).as_secs() >= UPLOAD_RATE_WINDOW_SECS {
        *entry = (now, 0);
    }
    if entry.1 >= UPLOAD_RATE_LIMIT {
        return false;
    }
    entry.1 += 1;
    true
}

fn write_bundle_file(path: &StdPath, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("create diagnostics dir: {error}"))?;
    }
    let tmp = path.with_extension("tar.gz.tmp");
    {
        let mut file = File::create(&tmp).map_err(|error| format!("write diagnostics bundle: {error}"))?;
        file.write_all(bytes)
            .map_err(|error| format!("write diagnostics bundle: {error}"))?;
        file.sync_all()
            .map_err(|error| format!("sync diagnostics bundle: {error}"))?;
    }
    fs::rename(&tmp, path).map_err(|error| format!("store diagnostics bundle: {error}"))?;
    Ok(())
}

fn remove_bundle_file(client_id: &str, filename: &str) {
    if let Ok(path) = bundle_path(client_id, filename) {
        let _ = fs::remove_file(path);
    }
}

pub async fn prune_client_bundles(
    repository: &ClientRepository,
    client_id: &str,
) -> Result<usize, String> {
    let now = Utc::now();
    let expired = repository
        .list_expired_diagnostics_bundles(client_id, &now.to_rfc3339())
        .await?;
    let overflow = repository
        .list_overflow_diagnostics_bundles(client_id, MAX_BUNDLES_PER_CLIENT)
        .await?;
    let mut removed = 0usize;
    let mut seen = std::collections::HashSet::new();
    for row in expired.into_iter().chain(overflow) {
        if !seen.insert(row.bundle_id.clone()) {
            continue;
        }
        repository
            .delete_diagnostics_bundle(client_id, &row.bundle_id)
            .await?;
        remove_bundle_file(&row.client_id, &row.filename);
        removed += 1;
    }
    Ok(removed)
}

pub async fn prune_all_expired(repository: &ClientRepository) -> Result<usize, String> {
    let now = Utc::now().to_rfc3339();
    let expired = repository.list_all_expired_diagnostics_bundles(&now).await?;
    let mut removed = 0usize;
    for row in expired {
        repository
            .delete_diagnostics_bundle(&row.client_id, &row.bundle_id)
            .await?;
        remove_bundle_file(&row.client_id, &row.filename);
        removed += 1;
    }
    Ok(removed)
}

pub async fn delete_client_bundle_files(repository: &ClientRepository, client_id: &str) {
    if let Ok(rows) = repository.list_diagnostics_bundles(client_id, 200).await {
        for row in rows {
            remove_bundle_file(client_id, &row.filename);
        }
    }
    if let Ok(dir) = bundle_dir(client_id) {
        let _ = fs::remove_dir_all(dir);
    }
}

fn command_id_from_request(query: &DiagnosticsBundleQuery, headers: &HeaderMap) -> Option<String> {
    query
        .command_id
        .as_deref()
        .or_else(|| {
            headers
                .get("X-Command-Id")
                .and_then(|value| value.to_str().ok())
        })
        .map(str::trim)
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 128
                && !value.chars().any(|character| character.is_control())
        })
        .map(ToOwned::to_owned)
}

pub async fn upload_diagnostics_bundle(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
    Query(query): Query<DiagnosticsBundleQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    require_client_command_token(&repository, &id, &headers).await?;
    if !repository
        .client_exists(&id)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".to_string()))?
    {
        return Err((StatusCode::NOT_FOUND, "client not found".to_string()));
    }
    if !allow_upload(&id) {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            "diagnostics upload rate limit exceeded".to_string(),
        ));
    }
    if body.len() > MAX_BUNDLE_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "diagnostics bundle exceeds 5 MiB".to_string(),
        ));
    }
    if let Err(error) = validate_gzip_bundle(&body) {
        return Err((StatusCode::BAD_REQUEST, error));
    }
    let _ = prune_all_expired(&repository).await;
    let _ = prune_client_bundles(&repository, &id).await;

    let bundle_id = Uuid::new_v4().to_string();
    let filename = format!("{bundle_id}.tar.gz");
    let path = bundle_path(&id, &filename)?;
    write_bundle_file(&path, &body).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;

    let now = Utc::now();
    let created_at = now.to_rfc3339();
    let expires_at = (now + Duration::days(RETENTION_DAYS)).to_rfc3339();
    let command_id = command_id_from_request(&query, &headers);
    let requested_by = if let Some(command_id) = command_id.as_deref() {
        repository
            .diagnostics_command_requester(&id, command_id)
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    let sha256 = sha256_hex(&body);
    if let Err(error) = repository
        .insert_diagnostics_bundle(
            &bundle_id,
            &id,
            command_id.as_deref(),
            &filename,
            body.len() as i64,
            &sha256,
            &created_at,
            &expires_at,
            requested_by.as_deref(),
        )
        .await
    {
        let _ = fs::remove_file(&path);
        log::error!("diagnostics bundle metadata insert failed: {error}");
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        ));
    }
    let _ = prune_client_bundles(&repository, &id).await;
    let _ = repository
        .record_audit_event(
            Some(&id),
            Some("client"),
            "client_diagnostics_upload",
            Some(&id),
            "success",
            Some(&format!("bundle_id={bundle_id} bytes={}", body.len())),
            &created_at,
        )
        .await;
    Ok(Json(serde_json::json!({
        "bundle_id": bundle_id,
        "client_id": id,
        "command_id": command_id,
        "filename": filename,
        "size_bytes": body.len(),
        "sha256": sha256,
        "created_at": created_at,
        "expires_at": expires_at,
    })))
}

pub async fn list_diagnostics_bundles(
    State(repository): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    if !repository
        .client_exists(&id)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".to_string()))?
    {
        return Err((StatusCode::NOT_FOUND, "client not found".to_string()));
    }
    let _ = prune_client_bundles(&repository, &id).await;
    let rows = repository
        .list_diagnostics_bundles(&id, 50)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".to_string()))?;
    let bundles = rows
        .into_iter()
        .map(|row| {
            serde_json::json!({
                "bundle_id": row.bundle_id,
                "client_id": row.client_id,
                "command_id": row.command_id,
                "filename": row.filename,
                "size_bytes": row.size_bytes,
                "sha256": row.sha256,
                "created_at": row.created_at,
                "expires_at": row.expires_at,
                "requested_by": row.requested_by,
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(serde_json::json!({
        "client_id": id,
        "count": bundles.len(),
        "bundles": bundles,
    })))
}

async fn download_bundle_inner(
    repository: ClientRepository,
    principal: crate::middleware::AuthenticatedPrincipal,
    id: String,
    bundle_id: String,
) -> Result<Response, (StatusCode, String)> {
    validate_client_identifier(&id)?;
    if !safe_component(&bundle_id) {
        return Err((StatusCode::BAD_REQUEST, "invalid bundle identifier".to_string()));
    }
    let row = repository
        .get_diagnostics_bundle(&id, &bundle_id)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "diagnostics bundle not found".to_string()))?;
    let path = bundle_path(&id, &row.filename)?;
    let bytes = fs::read(&path).map_err(|_| {
        (
            StatusCode::NOT_FOUND,
            "diagnostics bundle file not found".to_string(),
        )
    })?;
    if bytes.len() > MAX_BUNDLE_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "diagnostics bundle exceeds 5 MiB".to_string(),
        ));
    }
    let now = Utc::now().to_rfc3339();
    let _ = repository
        .record_audit_event(
            Some(&principal.username),
            Some(&principal.role),
            "client_diagnostics_download",
            Some(&id),
            "success",
            Some(&format!("bundle_id={bundle_id} bytes={}", bytes.len())),
            &now,
        )
        .await;
    let disposition = format!("attachment; filename=\"{}\"", row.filename);
    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/gzip"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?,
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

pub async fn download_diagnostics_bundle(
    State(repository): State<ClientRepository>,
    axum::extract::Extension(principal): axum::extract::Extension<crate::middleware::AuthenticatedPrincipal>,
    Path((id, bundle_id)): Path<(String, String)>,
) -> Result<Response, (StatusCode, String)> {
    download_bundle_inner(repository, principal, id, bundle_id).await
}

pub async fn download_diagnostics_bundle_alias(
    State(repository): State<ClientRepository>,
    axum::extract::Extension(principal): axum::extract::Extension<crate::middleware::AuthenticatedPrincipal>,
    Path((id, bundle_id)): Path<(String, String)>,
) -> Result<Response, (StatusCode, String)> {
    download_bundle_inner(repository, principal, id, bundle_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;

    fn gzip_bytes(payload: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(payload).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn gzip_validation_accepts_gzip_and_rejects_plain_or_oversized() {
        let gz = gzip_bytes(b"hello diagnostics");
        assert!(validate_gzip_bundle(&gz).is_ok());
        assert!(validate_gzip_bundle(b"not gzip").is_err());
        assert!(validate_gzip_bundle(&[0x1f, 0x8b, 0x00]).is_err());
        let oversized = vec![0u8; MAX_BUNDLE_BYTES + 1];
        assert!(validate_gzip_bundle(&oversized).is_err());
    }

    #[test]
    fn bundle_paths_reject_traversal() {
        assert!(bundle_path("client-a", "ok.tar.gz").is_ok());
        assert!(bundle_path("../etc", "ok.tar.gz").is_err());
        assert!(bundle_path("client-a", "../secret.tar.gz").is_err());
        assert!(bundle_path("client-a", "notes.txt").is_err());
    }
}
