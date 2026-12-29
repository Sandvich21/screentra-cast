//! GitHub Releases updater for the server application.
//!
//! Releases are expected to contain a prebuilt, signed update bundle. This
//! module never builds source code on the target server and delegates bundle
//! verification/application to `version::import_update_bundle`.

use crate::api::ClientRepository;
use crate::version::{self, UpdateResult};
use chrono::Utc;
use futures_util::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

const DEFAULT_REPOSITORY: &str = "Sandvich21/screentra-cast";
const DEFAULT_ASSET: &str = "screentra-cast-server-update.tar.gz";
const MAX_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_PERSISTED_JSON_BYTES: usize = 64 * 1024;
const MAX_RELEASE_METADATA_BYTES: usize = 4 * 1024 * 1024;
const CHECK_INTERVAL: Duration = Duration::from_secs(30 * 60);

static UPDATE_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

async fn read_release_json<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T, String> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RELEASE_METADATA_BYTES as u64)
    {
        return Err("GitHub release response exceeds size limit".to_string());
    }
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| format!("read GitHub release response: {error}"))?;
        if bytes.len().saturating_add(chunk.len()) > MAX_RELEASE_METADATA_BYTES {
            return Err("GitHub release response exceeds size limit".to_string());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|error| format!("parse GitHub release response: {error}"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateSettings {
    /// When enabled, the background loop checks and installs the selected channel.
    pub auto_update: bool,
    /// `stable` selects published stable releases; `rc` selects published
    /// GitHub pre-releases. Both channels still require the signed bundle.
    #[serde(default = "default_release_channel")]
    pub release_channel: String,
}

fn default_release_channel() -> String {
    "stable".to_string()
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            auto_update: false,
            release_channel: default_release_channel(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UpdateStatus {
    pub auto_update: bool,
    pub release_channel: String,
    pub state: String,
    pub current_version: String,
    /// Exact installed release tag (`v0.1.13-rc.3`); `current_version` is the bare Cargo version.
    #[serde(default)]
    pub current_tag: String,
    pub current_commit: String,
    pub checked_at: Option<String>,
    pub latest_tag: Option<String>,
    pub latest_version: Option<String>,
    pub latest_name: Option<String>,
    pub latest_url: Option<String>,
    pub latest_notes: Option<String>,
    pub latest_published_at: Option<String>,
    pub asset_name: Option<String>,
    pub asset_size_bytes: Option<u64>,
    pub asset_digest: Option<String>,
    pub blocked_release_tag: Option<String>,
    pub error: Option<String>,
    pub rollback_available: bool,
    pub previous_version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    name: Option<String>,
    html_url: String,
    body: Option<String>,
    published_at: Option<String>,
    prerelease: bool,
    draft: bool,
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize, Clone)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
}

fn state_path() -> PathBuf {
    PathBuf::from(version::install_dir_for_static()).join("server-update-status.json")
}

fn settings_path() -> PathBuf {
    PathBuf::from(version::install_dir_for_static()).join("server-update-settings.json")
}

fn repository() -> Result<String, String> {
    let value = std::env::var("SCREENTRA_CAST_GITHUB_REPO")
        .unwrap_or_else(|_| DEFAULT_REPOSITORY.to_string());
    let valid = value.split('/').count() == 2
        && value.split('/').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        });
    if valid {
        Ok(value)
    } else {
        Err("SCREENTRA_CAST_GITHUB_REPO must be in owner/repository form".to_string())
    }
}

fn asset_name() -> String {
    std::env::var("SCREENTRA_CAST_UPDATE_ASSET").unwrap_or_else(|_| DEFAULT_ASSET.to_string())
}

fn atomic_write_json<T: Serialize>(path: &PathBuf, value: &T) -> Result<(), String> {
    let bytes =
        serde_json::to_vec_pretty(value).map_err(|e| format!("serialize update state: {e}"))?;
    let tmp = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
    fs::write(&tmp, bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("replace {}: {e}", path.display())
    })
}

fn read_bounded_json(path: PathBuf) -> Option<Vec<u8>> {
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_PERSISTED_JSON_BYTES as u64 {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take((MAX_PERSISTED_JSON_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= MAX_PERSISTED_JSON_BYTES).then_some(bytes)
}

pub fn read_settings() -> UpdateSettings {
    read_bounded_json(settings_path())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn save_settings(settings: &UpdateSettings) -> Result<UpdateSettings, String> {
    let channel = validated_release_channel(&settings.release_channel)?;
    let settings = UpdateSettings {
        auto_update: settings.auto_update,
        release_channel: channel.to_string(),
    };
    let path = settings_path();
    atomic_write_json(&path, &settings)?;
    Ok(settings)
}

pub fn read_status() -> UpdateStatus {
    let settings = read_settings();
    let mut status = read_bounded_json(state_path())
        .and_then(|bytes| serde_json::from_slice::<UpdateStatus>(&bytes).ok())
        .unwrap_or_default();
    status.auto_update = settings.auto_update;
    status.release_channel = validated_release_channel(&settings.release_channel)
        .unwrap_or("stable")
        .to_string();
    status.rollback_available = version::rollback_available();
    status.previous_version = version::previous_version();
    // What is installed is a fact about this binary, not about the last check: a status written by the previous
    // binary (before an update restarted us) must not keep describing it.
    status.current_version = version::VERSION.to_string();
    status.current_tag = version::release_tag().to_string();
    status.current_commit = version::GIT_COMMIT.to_string();
    if status.state.is_empty() {
        status.state = "unknown".to_string();
    }
    reconcile_state(&mut status);
    status
}

/// A persisted "available"/"applying" is only true while the offered release is newer than what is installed.
/// After an update restarted the server into that release, nothing is available any more.
fn reconcile_state(status: &mut UpdateStatus) {
    if status.state != "available" && status.state != "applying" {
        return;
    }
    let offered = status.latest_tag.as_deref().unwrap_or("");
    if version::SemVer::parse(offered).is_some() && !version::is_newer_than_installed(offered) {
        status.state = "current".to_string();
        status.error = None;
        status.blocked_release_tag = None;
    }
}

fn write_status(status: &UpdateStatus) -> Result<(), String> {
    atomic_write_json(&state_path(), status)
}

fn error_status(message: impl Into<String>) -> UpdateStatus {
    let mut status = read_status();
    status.current_version = version::VERSION.to_string();
    status.current_tag = version::release_tag().to_string();
    status.current_commit = version::GIT_COMMIT.to_string();
    status.checked_at = Some(Utc::now().to_rfc3339());
    status.state = "error".to_string();
    status.error = Some(message.into());
    status
}

fn normalized_version(value: &str) -> &str {
    value.trim().trim_start_matches(['v', 'V'])
}

fn is_newer_release(tag: &str) -> bool {
    version::is_newer_than_installed(tag)
}

fn truncate_notes(body: Option<String>) -> Option<String> {
    body.map(|mut text| {
        if text.len() > 6000 {
            text.truncate(6000);
            text.push_str("\n…");
        }
        text
    })
}

fn github_client() -> Result<Client, String> {
    Client::builder()
        .user_agent("Screentra-Cast-Server-Updater")
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("create GitHub client: {e}"))
}

fn validated_release_channel(value: &str) -> Result<&'static str, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "stable" => Ok("stable"),
        "rc" | "release-candidate" | "pre-release" => Ok("rc"),
        _ => Err("release channel must be stable or rc".to_string()),
    }
}

fn selected_release_channel() -> &'static str {
    validated_release_channel(&read_settings().release_channel).unwrap_or("stable")
}

/// Both channels offer a release only when its full SemVer (pre-release part included) is newer than the installed
/// release tag: `0.1.13-rc.2 < 0.1.13-rc.3 < 0.1.13`.  The channel decides which releases are fetched (see
/// `fetch_release_for_channel`), not how they compare.
fn release_is_applicable(tag: &str, _channel: &str) -> bool {
    is_newer_release(tag)
}

/// Pick the release a server on `channel` should be offered. Drafts and releases without the update asset (a
/// published release whose build failed has none) are never offered. `stable` ignores pre-releases entirely, so a
/// release candidate is offered only to a server that opted in to the `rc` channel; `rc` follows the newest release of
/// either kind, so the final 0.1.21 supersedes 0.1.21-rc.N. The list is in creation order, not version order.
fn select_release(releases: Vec<GithubRelease>, channel: &str, configured_asset: &str) -> Result<GithubRelease, String> {
    let eligible = releases.into_iter()
        .filter(|release| !release.draft && (channel == "rc" || !release.prerelease))
        .filter(|release| release.assets.iter().any(|asset| asset.name == configured_asset));
    if channel == "rc" {
        eligible.max_by_key(|release| version::SemVer::parse(&release.tag_name))
    } else {
        // The stable list is GitHub's "latest" release, newest first.
        eligible.into_iter().next()
    }
    .ok_or_else(|| if channel == "rc" {
        format!("GitHub has no published release containing required asset {configured_asset}")
    } else {
        format!("GitHub has no published stable release containing required asset {configured_asset}")
    })
}

async fn fetch_release_for_channel(channel: &str) -> Result<(GithubRelease, GithubAsset), String> {
    let repo = repository()?;
    let configured_asset = asset_name();
    let url = if channel == "rc" {
        format!("https://api.github.com/repos/{repo}/releases?per_page=100")
    } else {
        format!("https://api.github.com/repos/{repo}/releases/latest")
    };
    let response = github_client()?.get(url).send().await
        .map_err(|e| format!("GitHub release request failed: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("GitHub release request returned HTTP {status}"));
    }
    let releases: Vec<GithubRelease> = if channel == "rc" {
        read_release_json(response).await?
    } else {
        vec![read_release_json(response).await?]
    };
    let release = select_release(releases, channel, &configured_asset)?;
    let asset = release.assets.iter().find(|asset| asset.name == configured_asset)
        .cloned().ok_or_else(|| "selected GitHub release asset disappeared".to_string())?;
    Ok((release, asset))
}

async fn fetch_latest_release() -> Result<(GithubRelease, GithubAsset), String> {
    fetch_release_for_channel(selected_release_channel()).await
}

fn release_status(release: &GithubRelease, asset: &GithubAsset) -> UpdateStatus {
    let mut status = read_status();
    status.auto_update = read_settings().auto_update;
    status.release_channel = selected_release_channel().to_string();
    status.current_version = version::VERSION.to_string();
    status.current_tag = version::release_tag().to_string();
    status.current_commit = version::GIT_COMMIT.to_string();
    status.checked_at = Some(Utc::now().to_rfc3339());
    status.latest_tag = Some(release.tag_name.clone());
    status.latest_version = Some(normalized_version(&release.tag_name).to_string());
    status.latest_name = release.name.clone();
    status.latest_url = Some(release.html_url.clone());
    status.latest_notes = truncate_notes(release.body.clone());
    status.latest_published_at = release.published_at.clone();
    status.asset_name = Some(asset.name.clone());
    status.asset_size_bytes = Some(asset.size);
    status.asset_digest = asset.digest.clone();
    status.error = None;
    status.state = if release_is_applicable(&release.tag_name, &status.release_channel) {
        "available".to_string()
    } else {
        "current".to_string()
    };
    status
}

pub async fn check_latest() -> Result<UpdateStatus, String> {
    match fetch_latest_release().await {
        Ok((release, asset)) => {
            let status = release_status(&release, &asset);
            write_status(&status)?;
            Ok(status)
        }
        Err(error) => {
            let status = error_status(error.clone());
            let _ = write_status(&status);
            Err(error)
        }
    }
}

async fn download_asset(asset: &GithubAsset) -> Result<PathBuf, String> {
    if asset.size > MAX_DOWNLOAD_BYTES {
        return Err(format!(
            "GitHub update asset is too large: {} bytes",
            asset.size
        ));
    }
    let path = PathBuf::from(version::install_dir_for_static()).join(format!(
        ".screentra-cast-github-update-{}.tar.gz",
        Uuid::new_v4()
    ));
    let response = github_client()?
        .get(&asset.browser_download_url)
        .send()
        .await
        .map_err(|e| format!("GitHub update download failed: {e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "GitHub update download returned HTTP {}",
            response.status()
        ));
    }
    let mut file = tokio::fs::File::create(&path)
        .await
        .map_err(|e| format!("create update staging file: {e}"))?;
    let mut received = 0u64;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("read GitHub update asset: {e}"))?;
        received = received.saturating_add(chunk.len() as u64);
        if received > MAX_DOWNLOAD_BYTES {
            let _ = tokio::fs::remove_file(&path).await;
            return Err("GitHub update asset exceeded the 1 GiB safety limit".to_string());
        }
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("stage GitHub update asset: {e}"))?;
    }
    file.flush()
        .await
        .map_err(|e| format!("flush GitHub update asset: {e}"))?;
    drop(file);

    if let Some(digest) = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
    {
        let verify_path = path.clone();
        let actual = tokio::task::spawn_blocking(move || version::sha256_of_file(&verify_path))
            .await
            .map_err(|e| format!("join GitHub asset hash task: {e}"))??;
        if actual != digest {
            let _ = tokio::fs::remove_file(&path).await;
            return Err(
                "GitHub update asset digest did not match the release metadata".to_string(),
            );
        }
    }
    Ok(path)
}

/// Check the latest stable release and, when newer, download and apply its
/// signed bundle. The caller owns the service restart step.
pub async fn apply_latest() -> Result<Option<UpdateResult>, String> {
    let lock = UPDATE_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    let (release, asset) = fetch_latest_release().await?;
    let status = release_status(&release, &asset);
    write_status(&status)?;
    if status.state != "available" {
        return Ok(None);
    }

    let path = match download_asset(&asset).await {
        Ok(path) => path,
        Err(error) => {
            let mut failed = status;
            failed.state = "error".to_string();
            failed.blocked_release_tag = failed.latest_tag.clone();
            failed.error = Some(error.clone());
            let _ = write_status(&failed);
            return Err(error);
        }
    };
    let import_path = path.clone();
    let result =
        tokio::task::spawn_blocking(move || version::import_update_bundle(&import_path, false))
            .await
            .map_err(|e| format!("join update import: {e}"))?;
    let _ = tokio::fs::remove_file(&path).await;
    match result {
        Ok(result) => {
            mark_applying(&result)?;
            Ok(Some(result))
        }
        Err(error) => {
            let mut failed = status;
            failed.state = "error".to_string();
            failed.blocked_release_tag = failed.latest_tag.clone();
            failed.error = Some(error.clone());
            let _ = write_status(&failed);
            Err(error)
        }
    }
}

pub fn mark_applying(result: &UpdateResult) -> Result<(), String> {
    let mut status = read_status();
    status.state = "applying".to_string();
    status.error = None;
    // Keep the tag of the release that was offered; fall back to the manifest (its exact tag, else the bare version).
    let manifest_tag = if result.manifest.release_tag.is_empty() {
        format!("v{}", result.manifest.version)
    } else {
        result.manifest.release_tag.clone()
    };
    if status.latest_tag.is_none() {
        status.latest_tag = Some(manifest_tag.clone());
        status.latest_version = Some(normalized_version(&manifest_tag).to_string());
    }
    status.blocked_release_tag = None;
    write_status(&status)
}

pub fn mark_error(error: impl Into<String>) -> Result<(), String> {
    let mut status = error_status(error);
    status.auto_update = read_settings().auto_update;
    write_status(&status)
}

/// Background opt-in updater. It waits after startup, then checks at a modest
/// cadence so enabling the checkbox cannot cause an immediate restart loop.
pub async fn run_auto_update_loop(repository: ClientRepository) {
    tokio::time::sleep(Duration::from_secs(60)).await;
    loop {
        if crate::maintenance::writes_paused() {
            tokio::time::sleep(CHECK_INTERVAL).await;
            continue;
        }
        if read_settings().auto_update {
            let _ = crate::advisory_lock::try_with_job_lock_for_repo(
                &repository,
                crate::advisory_lock::JOB_AUTO_UPDATE,
                || async {
                    let check = check_latest().await;
                    let blocked = matches!(
                        &check,
                        Ok(status)
                            if status.state == "available"
                                && status.blocked_release_tag.is_some()
                                && status.blocked_release_tag.as_deref() == status.latest_tag.as_deref()
                    );
                    if blocked {
                        log::warn!("Automatic GitHub update is paused after a failed release; retry it manually from System");
                    } else {
                        match apply_latest().await {
                            Ok(Some(result)) => {
                                let _ = repository
                                    .record_audit_event(
                                        Some("system"),
                                        Some("system"),
                                        "server_update_import",
                                        Some("github-latest"),
                                        "success",
                                        Some("signed GitHub release applied; restarting service"),
                                        &Utc::now().to_rfc3339(),
                                    )
                                    .await;
                                match tokio::task::spawn_blocking(version::restart_configured_service).await
                                {
                                    Ok(Ok(())) => {}
                                    Ok(Err(error)) => {
                                        let _ = mark_error(format!(
                                            "update applied but restart failed: {error}"
                                        ));
                                    }
                                    Err(error) => {
                                        let _ = mark_error(format!(
                                            "update applied but restart task failed: {error}"
                                        ));
                                    }
                                }
                                log::info!(
                                    "Automatic GitHub update applied: {}",
                                    result.manifest.version
                                );
                            }
                            Ok(None) => {}
                            Err(error) => {
                                let _ = repository
                                    .record_audit_event(
                                        Some("system"),
                                        Some("system"),
                                        "server_update_import",
                                        Some("github-latest"),
                                        "failure",
                                        Some("automatic GitHub update rejected or failed"),
                                        &Utc::now().to_rfc3339(),
                                    )
                                    .await;
                                log::warn!("Automatic GitHub update failed: {error}");
                            }
                        }
                    }
                },
            )
            .await;
        }
        tokio::time::sleep(CHECK_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use crate::version;
    use super::{
        is_newer_release, normalized_version, read_bounded_json, reconcile_state, release_is_applicable,
        validated_release_channel, select_release, GithubAsset, GithubRelease, UpdateStatus, MAX_PERSISTED_JSON_BYTES,
    };
    use std::fs;
    use uuid::Uuid;

    #[test]
    fn release_version_comparison_handles_v_prefix() {
        assert_eq!(normalized_version("v1.2.3"), "1.2.3");
        assert!(is_newer_release("999.0.0"));
        assert!(!is_newer_release("0.1.0"));
    }

    #[test]
    fn persisted_json_reader_rejects_oversized_files() {
        let path = std::env::temp_dir().join(format!("screentra-update-json-{}", Uuid::new_v4()));
        fs::write(&path, vec![b'x'; MAX_PERSISTED_JSON_BYTES + 1]).unwrap();
        assert!(read_bounded_json(path.clone()).is_none());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn release_channels_are_limited_to_stable_and_rc() {
        assert_eq!(validated_release_channel("stable"), Ok("stable"));
        assert_eq!(validated_release_channel("release-candidate"), Ok("rc"));
        assert!(validated_release_channel("branch-main").is_err());
        assert!(release_is_applicable("v9.0.0-rc.1", "rc"));
    }

    fn gh(tag: &str, prerelease: bool, with_asset: bool) -> GithubRelease {
        GithubRelease {
            tag_name: tag.into(), name: None, html_url: String::new(), body: None, published_at: None, prerelease, draft: false,
            assets: if with_asset { vec![GithubAsset { name: "u.tar.gz".into(), browser_download_url: String::new(), size: 1, digest: None }] } else { vec![] },
        }
    }

    #[test]
    fn release_candidates_are_offered_only_on_the_rc_channel() {
        // Creation order, newest first, as GitHub lists them: an rc, the failed (file-less) v0.1.19, the stable 0.1.20.
        let list = || vec![gh("v0.1.21-rc.1", true, true), gh("v0.1.19", false, false), gh("v0.1.20", false, true), gh("v0.1.21-rc.2", true, true)];
        assert_eq!(select_release(list(), "stable", "u.tar.gz").unwrap().tag_name, "v0.1.20", "stable servers never see an rc");
        assert_eq!(select_release(list(), "rc", "u.tar.gz").unwrap().tag_name, "v0.1.21-rc.2", "the rc channel takes the highest version");
        let mut with_final = list(); with_final.push(gh("v0.1.21", false, true));
        assert_eq!(select_release(with_final, "rc", "u.tar.gz").unwrap().tag_name, "v0.1.21", "the final outranks its rcs");
        assert!(select_release(vec![gh("v0.1.19", false, false)], "stable", "u.tar.gz").is_err(), "no asset, no offer");
        assert!(select_release(vec![gh("v0.1.21-rc.1", true, true)], "stable", "u.tar.gz").is_err(), "only an rc exists: stable gets nothing");
        // An installed rc is older than its final and newer than the previous final.
        assert!(version::is_newer_release_than("v0.1.21", "v0.1.21-rc.1") == Some(true));
        assert!(version::is_newer_release_than("v0.1.21-rc.1", "v0.1.20") == Some(true));
        assert!(version::is_newer_release_than("v0.1.21-rc.1", "v0.1.21") == Some(false));
    }

    #[test]
    fn prerelease_ordering_decides_whether_a_release_is_offered() {
        // Whatever is installed, the same tag is never offered again and every older tag is not.
        let installed = version::release_tag();
        assert!(!release_is_applicable(installed, "rc"));
        assert!(!release_is_applicable(installed, "stable"));
        let current = version::SemVer::parse(installed).expect("release-tag.txt is a semver tag");
        let next_rc = format!("v{}.{}.{}-rc.99", current.major, current.minor, current.patch);
        // rc.99 outranks every shipped rc of this version, and the final release outranks all of its rcs.
        assert_eq!(release_is_applicable(&next_rc, "rc"), version::SemVer::parse(&next_rc).unwrap() > current);
        let final_release = format!("v{}.{}.{}", current.major, current.minor, current.patch);
        assert_eq!(release_is_applicable(&final_release, "rc"), current.is_prerelease());
        assert!(release_is_applicable(&format!("v{}.{}.{}", current.major, current.minor, current.patch + 1), "stable"));
        assert!(!release_is_applicable("not-a-version", "rc"));
    }

    #[test]
    fn stale_applying_state_clears_once_the_release_is_installed() {
        let tag = version::release_tag().to_string();
        let mut applying = UpdateStatus {
            state: "applying".into(),
            latest_tag: Some(tag.clone()),
            error: Some("update applied but restart failed".into()),
            ..UpdateStatus::default()
        };
        reconcile_state(&mut applying);
        assert_eq!((applying.state.as_str(), applying.error), ("current", None));
        let mut newer = UpdateStatus { state: "available".into(), latest_tag: Some("v999.0.0-rc.1".into()), ..UpdateStatus::default() };
        reconcile_state(&mut newer);
        assert_eq!(newer.state, "available");
        let mut failed = UpdateStatus { state: "error".into(), latest_tag: Some(tag), error: Some("x".into()), ..UpdateStatus::default() };
        reconcile_state(&mut failed);
        assert_eq!(failed.state, "error");
    }

    #[test]
    fn stable_channel_does_not_downgrade() {
        assert!(!release_is_applicable("v0.1.0", "stable"));
    }
}
